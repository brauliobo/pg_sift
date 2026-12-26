//! Rust test harness replacing `src/col/f1/test/set_damage.c`.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_runs::{
    SiftCPaggColC, SiftCRunC, sift_crun_entries, sift_crun_head, sift_crun_matches, sift_crun_total,
};
use crate::am_table_ffi::f1_setsum::{SiftCSetC, sift_cset_keys};
use crate::am_table_ffi::f1_setsum_query::{sift_cset_matches, sift_cset_open};
use crate::f1::core::SiftCChunkC;
use crate::f1::core::SiftCUnitViewC;
use crate::f1::core::chunk_dec::sift_rs_cchunk_decode;
use crate::f1::core::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk, sift_rs_cunit_keys};
use crate::f1::seg::SiftColSegmentC;
use crate::f1::seg::seg_core_ffi::sift_rs_cseg_unit;
use crate::f1::seg::seg_test::{
    sift_rs_cseg_test_ktab_span, sift_rs_cseg_test_point_span, sift_rs_cseg_test_run_span,
    sift_rs_cseg_test_set_span, sift_rs_cseg_test_super_span,
};
use crate::f1::seg::sets_ffi::{sift_rs_cseg_run, sift_rs_cseg_run_blob, sift_rs_cseg_set};
use crate::ffi_guard;
use crate::guard::host_try;

use crate::f1::consts::SIFT_CRUN_ORD;
use crate::table::col::setsum::SIFT_CSET_BLOOM;
use crate::table::col::setsum::SIFT_CSET_EXACT;
use crate::table::col::setsum::SIFT_CSET_HDR;
use crate::table::col::setsum::SIFT_CSET_PLIST;
use crate::table::col::setsum::SIFT_CSET_PRES;
const SIFT_CRUN_IDENT: u8 = 2;
use crate::f1::consts::SIFT_COL_PAD;
use crate::f1::consts::SIFT_CRUN_HDR;

/// C-ABI result counters matching `BlobDamage` in `set_damage.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlobDamage {
    pub blobs: i64,
    pub kinds: [i64; 2],
    pub intact: i64,
    pub matching: i64,
    pub cut: i64,
    pub cut_accepted: i64,
    pub named: i64,
    pub named_accepted: i64,
    pub damaged: i64,
    pub accepted: i64,
    pub missed: i64,
}

const TEST_VALS: [u8; 6] = [0x00, 0x01, 0x02, 0x7F, 0x80, 0xFF];

/// Runs small-set damage checks for one stored unit (`seg`, `u`), updating `d`.
/// Reads and parses unit `u` of `seg`.
unsafe fn parse_seg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
) -> Result<(usize, SiftCUnitViewC), SiftError> {
    // SAFETY: reads segment schema and unit record.
    let (sc, ncols) = unsafe { ((*seg).schema, (*(*seg).schema).ncols as usize) };
    let mut rlen = 0u32;
    let mut rec = ptr::null();
    // SAFETY: reads stored unit bytes.
    host_try(|eb| unsafe { sift_rs_cseg_unit(seg, u, &mut rlen, &mut rec, eb) })?;
    let mut uv = MaybeUninit::<SiftCUnitViewC>::zeroed();
    // SAFETY: parses unit view.
    if !unsafe { sift_cunit_parse(rec, rlen, sc.cast(), uv.as_mut_ptr()) } {
        return Err(SiftError::Invariant {
            msg: "unit does not parse".into(),
        });
    }
    // SAFETY: `uv` initialized by `sift_cunit_parse`.
    Ok((ncols, unsafe { uv.assume_init() }))
}

/// Extracts and decodes the chunk keys for column `c` in `uv`.
unsafe fn decode_unit_chunk_keys(
    uv: &SiftCUnitViewC,
    c: usize,
) -> Result<(SiftCChunkC, Vec<i64>), SiftError> {
    let mut ch = MaybeUninit::<SiftCChunkC>::zeroed();
    let mut has_ch = false;
    // SAFETY: extracts chunk for column `c`.
    host_try(|eb| unsafe {
        sift_rs_cunit_chunk(uv, c as c_int, ch.as_mut_ptr(), &mut has_ch, eb)
    })?;
    if !has_ch {
        return Err(SiftError::Invariant {
            msg: "unit has no chunk".into(),
        });
    }
    // SAFETY: `ch` initialized by `sift_rs_cunit_chunk`.
    let ch = unsafe { ch.assume_init() };
    let mut keys = vec![0i64; ch.n as usize + SIFT_COL_PAD / 8];
    // SAFETY: decodes chunk keys.
    host_try(|eb| unsafe { sift_rs_cchunk_decode(&ch, keys.as_mut_ptr(), eb) })?;
    Ok((ch, keys))
}

///
/// # Safety
/// `seg`, `d`, and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_test_unit_set_damage(
    seg: *mut SiftColSegmentC,
    u: u32,
    max_blobs: i64,
    d: *mut CBlobDamage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads segment schema and parses unit `u`.
        let (ncols, uv) = unsafe { parse_seg_unit_view(seg, u)? };
        // SAFETY: `d` is valid.
        let d = unsafe { &mut *d };
        for c in 0..ncols {
            if d.blobs >= max_blobs {
                break;
            }
            let mut len = 0u32;
            let mut blob = ptr::null();
            // SAFETY: reads set summary blob for `(c, u)`.
            host_try(|eb| unsafe {
                sift_rs_cseg_set(seg, c as c_int, u, &mut len, &mut blob, eb)
            })?;
            if blob.is_null() {
                continue;
            }
            d.blobs += 1;
            let len_u = len as usize;
            // SAFETY: copies `blob[..len]` because subsequent seg reads reuse its buffer.
            let orig = unsafe { core::slice::from_raw_parts(blob, len_u) }.to_vec();
            let mut copy = orig.clone();
            // SAFETY: decodes chunk keys for column `c`.
            let (ch, raw_keys) = unsafe { decode_unit_chunk_keys(&uv, c)? };
            let pcol = SiftCPaggColC {
                key: raw_keys.as_ptr(),
                nulls: ch.nulls,
                ovf: ch.ovf,
                n: ch.n,
                ready: true,
                ranged: false,
                lo: 0,
                hi: 0,
            };
            let mut keys = vec![0i64; (ch.n as usize).max(1)];
            // SAFETY: extracts distinct set keys.
            let nd = unsafe { sift_cset_keys(&pcol, keys.as_mut_ptr()) };
            let mut s = MaybeUninit::<SiftCSetC>::zeroed();
            // SAFETY: opens intact set summary.
            if unsafe { sift_cset_open(orig.as_ptr(), len, s.as_mut_ptr()) } {
                let sv = unsafe { s.assume_init() };
                d.intact += 1;
                if sv.kind == SIFT_CSET_EXACT {
                    d.kinds[0] += 1;
                }
                if sv.kind == SIFT_CSET_BLOOM {
                    d.kinds[1] += 1;
                }
                // SAFETY: verifies summary matches decoded keys.
                if unsafe { sift_cset_matches(&sv, keys.as_ptr(), nd) } {
                    d.matching += 1;
                }
            }
            for l in 0..len {
                d.cut += 1;
                // SAFETY: tests truncated length `l`.
                if unsafe { sift_cset_open(copy.as_ptr(), l, s.as_mut_ptr()) } {
                    d.cut_accepted += 1;
                }
            }
            for i in 0..len_u {
                if len_u > 512
                    && i >= 64
                    && i + 64 < len_u
                    && (i + d.blobs as usize) % (len_u / 256) != 0
                {
                    continue;
                }
                for &vbyte in &TEST_VALS {
                    if orig[i] == vbyte {
                        continue;
                    }
                    if i == 0 && orig[0] == SIFT_CSET_PLIST && vbyte == SIFT_CSET_EXACT {
                        continue;
                    }
                    copy[i] = vbyte;
                    d.damaged += 1;
                    // SAFETY: tests single-byte corruption.
                    if unsafe { sift_cset_open(copy.as_ptr(), len, s.as_mut_ptr()) } {
                        d.accepted += 1;
                        let sv = unsafe { s.assume_init() };
                        if unsafe { sift_cset_matches(&sv, keys.as_ptr(), nd) } {
                            d.missed += 1;
                        }
                    }
                }
                copy[i] = orig[i];
            }
            for f in 0..11 {
                copy.copy_from_slice(&orig);
                let mut skip = false;
                let mut test_len = len;
                match f {
                    0 => copy[2] = 1,
                    1 => copy[3] = 0x80,
                    2 => copy[0] = 0,
                    3 => copy[0] = 6,
                    4 => copy[4..8].copy_from_slice(&0u32.to_ne_bytes()),
                    5 => copy[4..8].copy_from_slice(&u32::MAX.to_ne_bytes()),
                    6 => {
                        if orig[0] == SIFT_CSET_PRES {
                            skip = true;
                        } else {
                            copy[1] = 0;
                        }
                    }
                    7 => {
                        copy[1] = if orig[0] == SIFT_CSET_EXACT || orig[0] == SIFT_CSET_PLIST {
                            3
                        } else {
                            17
                        };
                    }
                    8 => {
                        if orig[0] == SIFT_CSET_EXACT || orig[0] == SIFT_CSET_PLIST {
                            skip = true;
                        } else {
                            copy[8..16].copy_from_slice(&u64::MAX.to_ne_bytes());
                        }
                    }
                    9 => {
                        if orig[0] == SIFT_CSET_EXACT || orig[0] == SIFT_CSET_PLIST {
                            let w = orig[1] as usize;
                            if w > 8 || len_u < SIFT_CSET_HDR + 2 * w {
                                skip = true;
                            } else {
                                copy[SIFT_CSET_HDR..SIFT_CSET_HDR + w].copy_from_slice(
                                    &orig[SIFT_CSET_HDR + w..SIFT_CSET_HDR + 2 * w],
                                );
                                copy[SIFT_CSET_HDR + w..SIFT_CSET_HDR + 2 * w]
                                    .copy_from_slice(&orig[SIFT_CSET_HDR..SIFT_CSET_HDR + w]);
                            }
                        } else {
                            copy[SIFT_CSET_HDR..].fill(0);
                        }
                    }
                    _ => test_len = len - 1,
                }
                if skip {
                    continue;
                }
                d.named += 1;
                // SAFETY: tests named header corruption.
                if unsafe { sift_cset_open(copy.as_ptr(), test_len, s.as_mut_ptr()) } {
                    d.named_accepted += 1;
                }
            }
        }
        Ok(())
    })
}

/// Runs sorted-run damage checks for one stored unit (`seg`, `u`), updating `d`.
///
/// # Safety
/// `seg`, `d`, and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_test_unit_run_damage(
    seg: *mut SiftColSegmentC,
    u: u32,
    max_blobs: i64,
    d: *mut CBlobDamage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads schema, unit superblock id and parses unit `u`.
        let (sc, sb_id) = unsafe { ((*seg).schema, (*(*seg).sbdir.add(u as usize)).id) };
        let (ncols, uv) = unsafe { parse_seg_unit_view(seg, u)? };
        // SAFETY: `d` is valid.
        let d = unsafe { &mut *d };
        for c in 0..ncols {
            if d.blobs >= max_blobs {
                break;
            }
            let mut r = MaybeUninit::<SiftCRunC>::zeroed();
            let mut at = 0u64;
            let mut has_r = false;
            // SAFETY: reads sorted run descriptor for `(c, u)`.
            host_try(|eb| unsafe {
                sift_rs_cseg_run(seg, c as c_int, u, r.as_mut_ptr(), &mut at, &mut has_r, eb)
            })?;
            if !has_r {
                continue;
            }
            // SAFETY: `r` initialized when `has_r`.
            let r = unsafe { r.assume_init() };
            d.blobs += 1;
            // SAFETY: computes total run blob length.
            let len = unsafe { sift_crun_total(&r) };
            let len_u = len as usize;
            let mut orig = vec![0u8; len_u];
            let mut copy = vec![0u8; len_u];
            let mut ords = vec![0u32; r.n as usize + 1];
            // SAFETY: reads raw run blob bytes.
            host_try(|eb| unsafe { sift_rs_cseg_run_blob(seg, at, &r, orig.as_mut_ptr(), eb) })?;
            // SAFETY: decodes chunk keys and unit addresses.
            let (ch, keys) = unsafe { decode_unit_chunk_keys(&uv, c)? };
            let mut addr = vec![0u64; ch.n as usize];
            host_try(|eb| unsafe { sift_rs_cunit_keys(&uv, sb_id, addr.as_mut_ptr(), eb) })?;
            let pcol = SiftCPaggColC {
                key: keys.as_ptr(),
                nulls: ch.nulls,
                ovf: ch.ovf,
                n: ch.n,
                ready: true,
                ranged: false,
                lo: 0,
                hi: 0,
            };
            // SAFETY: reads column def pointer.
            let def = unsafe { (*sc).cols.add(c) };
            if r.kind == SIFT_CRUN_ORD {
                d.kinds[0] += 1;
            }
            if r.kind == SIFT_CRUN_IDENT {
                d.kinds[1] += 1;
            }
            let mut r2 = MaybeUninit::<SiftCRunC>::zeroed();
            // SAFETY: checks intact run header and matches.
            if unsafe { sift_crun_head(orig.as_ptr(), len, r.n, r2.as_mut_ptr()) } {
                d.intact += 1;
                if unsafe {
                    sift_crun_matches(def.cast(), &pcol, addr.as_ptr(), orig.as_ptr(), len)
                } {
                    d.matching += 1;
                }
            }
            for l in 0..len {
                d.cut += 1;
                // SAFETY: tests truncated length `l`.
                if unsafe { sift_crun_head(orig.as_ptr(), l, r.n, r2.as_mut_ptr()) } {
                    d.cut_accepted += 1;
                }
            }
            for i in 0..len_u {
                for &vbyte in &TEST_VALS {
                    copy.copy_from_slice(&orig);
                    if copy[i] == vbyte {
                        continue;
                    }
                    copy[i] = vbyte;
                    d.damaged += 1;
                    // SAFETY: tests single-byte corruption on run blob.
                    if unsafe { sift_crun_head(copy.as_ptr(), len, r.n, r2.as_mut_ptr()) } {
                        let r2v = unsafe { r2.assume_init() };
                        if unsafe {
                            sift_crun_entries(
                                &r2v,
                                copy.as_ptr().add(SIFT_CRUN_HDR),
                                0,
                                r2v.n,
                                ords.as_mut_ptr(),
                            )
                        } {
                            d.accepted += 1;
                            if unsafe {
                                sift_crun_matches(
                                    def.cast(),
                                    &pcol,
                                    addr.as_ptr(),
                                    copy.as_ptr(),
                                    len,
                                )
                            } {
                                d.missed += 1;
                            }
                        }
                    }
                }
            }
            for f in 0..8 {
                copy.copy_from_slice(&orig);
                match f {
                    0 => copy[2] = 1,
                    1 => copy[3] = 0x80,
                    2 => copy[0] = 0,
                    3 => copy[0] = 3,
                    4 => copy[4..8].copy_from_slice(&(r.n + 1).to_ne_bytes()),
                    5 => copy[8..12].copy_from_slice(&u32::MAX.to_ne_bytes()),
                    6 => copy[12..16].copy_from_slice(&u32::MAX.to_ne_bytes()),
                    _ => copy[1] = if copy[1] == 4 { 1 } else { 4 },
                }
                d.named += 1;
                // SAFETY: tests named header corruption.
                if unsafe { sift_crun_head(copy.as_ptr(), len, r.n, r2.as_mut_ptr()) } {
                    d.named_accepted += 1;
                }
            }
        }
        Ok(())
    })
}

/// Dispatches `sift_rs_cseg_test_*_span` (`which`: 0=super, 1=run, 2=set, 3=ktab, 4=point).
///
/// # Safety
/// `seg`, `off`, `len`, `used`, `out`, and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_test_seg_span(
    which: c_int,
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated pointers to direct Rust span probe.
    unsafe {
        match which {
            0 => sift_rs_cseg_test_super_span(seg, off, len, out, err),
            1 => sift_rs_cseg_test_run_span(seg, off, len, used, out, err),
            2 => sift_rs_cseg_test_set_span(seg, off, len, used, out, err),
            3 => sift_rs_cseg_test_ktab_span(seg, off, len, used, out, err),
            _ => sift_rs_cseg_test_point_span(seg, off, len, used, out, err),
        }
    }
}

#[allow(dead_code)]
fn _unused_c_void(_: *mut c_void) {}
