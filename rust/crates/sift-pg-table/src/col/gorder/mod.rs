//! C-ABI FFI exports for Format 1 global-order block construction (`gorder/gorder.c`).

pub mod chunks;
pub mod dec;
pub mod meta;
pub mod read;
pub mod seek;
pub use sift_pg_col::host::types::StringInfoDataC;

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::varint::put_varint;
use sift_pg_base::guard::opt_slice;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf};
use sift_codec::CcPolicy;

use crate::col::dict::SiftCDictC;
use crate::col::dict_order::sift_cdict_str;
use crate::col::dict_ser::{pack_u32_bits, perm_bits};
use crate::col::gorder::chunks::OrdEnt;
use crate::col::gorder::chunks::SIFT_CGORD_POS_MAX_GAP;
use crate::col::gorder::chunks::compact_smaller;
use crate::col::gorder::chunks::cpoint_tid_code;
use crate::col::gorder::chunks::encode_plain_chunk;
use crate::col::gorder::chunks::pad8;
use crate::col::gorder::chunks::pos_smaller;
use crate::col::gorder::chunks::seek_upgrade;
use crate::col::gorder::meta::SIFT_CGORD_L_COMPACT;
use crate::col::gorder::meta::SIFT_CGORD_L_WHOLE;
use crate::col::gorder::meta::sift_cgord_ends;
use crate::col::gorder::meta::sift_cgord_rows;
use crate::col::gorder::read::SIFT_CGORD_DIRENT;
use crate::col::gorder::read::SIFT_CGORD_HDR;
use crate::col::gorder::read::SIFT_CGORD_MAGIC;
use crate::col::gorder::read::SIFT_CGORD_ROWS_FINE;
use crate::col::gorder::read::SIFT_CGORD_STR_BLK;
use crate::col::gorder::read::SIFT_CGORD_VERSION;
use crate::col::gorder::read::SIFT_CGORD_VERSION_COMPACT;
use crate::col::gorder::read::SIFT_CGORD_VERSION_GROUP;
use crate::col::gorder::read::SIFT_CGORD_VERSION_GROUPQ;
use crate::col::gorder::read::SIFT_CGORD_VERSION_TEXT;
use crate::col::gorder::read::SIFT_CGORD_VERSION_TEXTPERM;
use crate::col::gorder::seek::SiftCGOrdGrpC;
use crate::col::gorder::seek::encode_grp_pack_vec;
use crate::host_helpers::{host_limit, si_append};
use sift_pg_base::abi::consts::SIFT_GQ_Q;
use sift_pg_base::c::sift_host_buffile_create_temp;
use sift_pg_base::c::sift_host_buffile_write;

pub const SIFT_ESET_BLOCK: usize = 512;

/// C-ABI mirror of `SiftEnt` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntC {
    pub key: i64,
    pub code: u64,
}

/// Callback reading up to `m` sorted entries from `SiftEntSrc` (`sift_esrc_read`).
pub type SiftEntSrcReadFn =
    unsafe extern "C" fn(src: *mut c_void, out: *mut SiftEntC, m: u32) -> u32;

/// C-ABI mirror of `SiftBlob` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBlobC {
    pub cxt: *mut HostMemCtx,
    pub mem: usize,
    pub head: StringInfoDataC,
    pub file: *mut HostBufFile,
    pub flen: u64,
    pub tail: StringInfoDataC,
}

/// C-ABI mirror of `SiftCGOrdPlain` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdPlainC {
    pub key: *const i64,
    pub tid: *const u64,
    pub nvals: u32,
    pub ntid: *const u64,
    pub nnull: u32,
}

fn group_runs(ent: &[OrdEnt], from: usize, n: usize, nulls: bool) -> Vec<SiftCGOrdGrpC> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        let mut j = i + 1;
        while j < n && ent[from + j].group == ent[from + i].group {
            j += 1;
        }
        let mut g = SiftCGOrdGrpC {
            group: ent[from + i].group,
            ..crate::col::gorder::seek::SiftCGOrdGrpC::default()
        };
        if nulls {
            g.nstart = (from + i) as u32;
            g.ncount = (j - i) as u32;
        } else {
            g.vstart = (from + i) as u32;
            g.vcount = (j - i) as u32;
        }
        out.push(g);
        i = j;
    }
    out
}

fn entry_positions(plain: &SiftCGOrdPlainC, ent: &[OrdEnt]) -> Vec<i64> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nvals = plain.nvals as usize;
        let nnull = plain.nnull as usize;
        let mut pe = Vec::with_capacity(nvals + nnull);
        for i in 0..nvals {
            pe.push(OrdEnt {
                group: 0,
                key: *plain.key.add(i),
                code: cpoint_tid_code(*plain.tid.add(i)),
            });
        }
        for i in 0..nnull {
            pe.push(OrdEnt {
                group: 0,
                key: 0,
                code: cpoint_tid_code(*plain.ntid.add(i)),
            });
        }
        pe[..nvals].sort_unstable();
        pe[nvals..].sort_unstable();
        for (idx, item) in pe.iter_mut().enumerate() {
            item.group = idx as i64;
        }
        pe.sort_unstable_by_key(|x| x.code);
        let mut pv = Vec::with_capacity(ent.len());
        for item in ent {
            if let Ok(pos) = pe.binary_search_by_key(&item.code, |x| x.code) {
                pv.push(pe[pos].group);
            } else {
                pv.push(0);
            }
        }
        pv
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_block(
    mut ent: Option<Vec<OrdEnt>>,
    src: *mut c_void,
    read_fn: Option<SiftEntSrcReadFn>,
    nvals: u32,
    nnull: u32,
    gcol: c_int,
    grouped: bool,
    dense: bool,
    out: *mut SiftBlobC,
    collid: u32,
    strs: Option<&[u8]>,
    strver: u32,
    head: u32,
    vtotal: u32,
    layout: c_int,
    plain: *const SiftCGOrdPlainC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if out.is_null() {
            return;
        }
        let compact = !grouped && layout != SIFT_CGORD_L_WHOLE;
        let gcompact = grouped && layout != SIFT_CGORD_L_WHOLE;
        let mut anycompact = false;
        let n = u64::from(nvals) + u64::from(nnull);
        let crows = sift_cgord_rows();
        let nchunks = n.div_ceil(u64::from(crows)) as u32;
        let mut hdr: [u32; 8] = [
            SIFT_CGORD_MAGIC,
            if strs.is_some() {
                strver
            } else {
                SIFT_CGORD_VERSION
            },
            n as u32,
            nvals,
            nchunks,
            crows,
            head,
            vtotal,
        ];
        if compact {
            hdr[1] = SIFT_CGORD_VERSION_COMPACT;
            hdr[6] = SIFT_GQ_Q;
            hdr[7] = 0;
        }
        if let Some(sb) = strs {
            hdr[6] = collid;
            hdr[7] = sb.len() as u32;
        }
        if let Some(ref mut ev) = ent {
            ev[..nvals as usize].sort_unstable();
            ev[nvals as usize..].sort_unstable();
        }

        let mut gs: Vec<SiftCGOrdGrpC> = Vec::new();
        let mut gtab: Vec<u8> = Vec::new();
        let mut pv: Option<Vec<i64>> = None;
        if grouped && let Some(ref ev) = ent {
            let gv = group_runs(ev, 0, nvals as usize, false);
            let gn = group_runs(ev, nvals as usize, nnull as usize, true);
            let mut i = 0usize;
            let mut j = 0usize;
            while i < gv.len() || j < gn.len() {
                if j >= gn.len() || (i < gv.len() && gv[i].group < gn[j].group) {
                    gs.push(gv[i]);
                    i += 1;
                } else if i >= gv.len() || gn[j].group < gv[i].group {
                    gs.push(gn[j]);
                    j += 1;
                } else {
                    let mut merged = gv[i];
                    merged.nstart = gn[j].nstart;
                    merged.ncount = gn[j].ncount;
                    gs.push(merged);
                    i += 1;
                    j += 1;
                }
            }
            let mut vnext = 0u32;
            let mut nnext = nvals;
            for g in &mut gs {
                if g.vcount == 0 {
                    g.vstart = vnext;
                }
                if g.ncount == 0 {
                    g.nstart = nnext;
                }
                vnext = g.vstart + g.vcount;
                nnext = g.nstart + g.ncount;
            }
            hdr[1] = SIFT_CGORD_VERSION_GROUP;
            hdr[6] = gs.len() as u32;
            hdr[7] = (gcol as u32) + 1;
            if nnull == 0 {
                hdr[7] |= encode_grp_pack_vec(&mut gtab, &gs, nvals);
            }
            let max_gap = host_limit(c"gord_pos_gap", SIFT_CGORD_POS_MAX_GAP).max(0) as u64;
            if !plain.is_null() && (gs.len() as u64) <= 4 * max_gap {
                pv = Some(entry_positions(&*plain, ev));
            }
        }

        let pol = CcPolicy::default();
        let out_ref = &mut *out;
        let mem_limit = out_ref.mem;
        let mut sink_mem: Vec<u8> = Vec::new();
        let mut sink_file: *mut HostBufFile = ptr::null_mut();
        let mut sink_len = 0u64;
        let mut dir = vec![crate::col::gorder::seek::SiftCGOrdDirC::default(); nchunks as usize];
        let mut kv = vec![0i64; crows as usize];
        let mut av = vec![0i64; crows as usize];
        let mut es = vec![SiftEntC::default(); crows as usize];
        let mut cb = Vec::new();

        for c in 0..nchunks {
            let at = u64::from(c) * u64::from(crows);
            let m = u64::from(crows).min(n - at) as usize;
            if let Some(ref ev) = ent {
                for i in 0..m {
                    kv[i] = ev[at as usize + i].key;
                    av[i] = ev[at as usize + i].code as i64;
                }
            } else if let Some(rf) = read_fn {
                let _ = rf(src, es.as_mut_ptr(), m as u32);
                for i in 0..m {
                    kv[i] = es[i].key;
                    av[i] = es[i].code as i64;
                }
            }
            dir[c as usize].first = kv[0];
            dir[c as usize].off = sink_len as u32;
            cb.clear();
            let want_compact = if grouped {
                gcompact && at + (m as u64) <= u64::from(nvals)
            } else {
                let ends = u64::from(sift_cgord_ends());
                compact && at >= 2 * ends && at + (m as u64) + 2 * ends <= u64::from(nvals)
            };
            let mut cmp = false;
            if want_compact {
                let eslice = ent.as_ref().map(|v| &v[at as usize..at as usize + m]);
                cmp = compact_smaller(
                    &mut cb,
                    &mut dir[c as usize],
                    eslice,
                    &kv[..m],
                    &av[..m],
                    dense,
                    layout == SIFT_CGORD_L_COMPACT,
                    pol,
                );
            } else {
                encode_plain_chunk(
                    &mut cb,
                    &mut dir[c as usize],
                    &kv[..m],
                    &av[..m],
                    dense,
                    pol,
                );
                seek_upgrade(&mut cb, &mut dir[c as usize], &kv[..m], &av[..m], dense);
            }
            if let (Some(pvs), Some(ev)) = (&pv, &ent)
                && pos_smaller(
                    &mut cb,
                    &mut dir[c as usize],
                    &ev[at as usize..at as usize + m],
                    &pvs[at as usize..at as usize + m],
                )
            {
                cmp = false;
            }
            anycompact |= cmp;
            sink_mem.extend_from_slice(&cb);
            sink_len += cb.len() as u64;
            if sink_mem.len() >= mem_limit {
                if sink_file.is_null() {
                    let mut eb = SiftErrBuf::zeroed();
                    let _ = sift_host_buffile_create_temp(false, &mut sink_file, &mut eb);
                }
                if !sink_file.is_null() {
                    let mut eb = SiftErrBuf::zeroed();
                    let _ = sift_host_buffile_write(
                        sink_file,
                        sink_mem.as_ptr(),
                        sink_mem.len(),
                        &mut eb,
                    );
                    sink_mem.clear();
                }
            }
        }

        if grouped && anycompact {
            hdr[1] = SIFT_CGORD_VERSION_GROUPQ;
        }
        if compact && !anycompact {
            hdr[1] = SIFT_CGORD_VERSION;
            hdr[6] = head;
            hdr[7] = vtotal;
        }

        let mut head_bytes =
            Vec::with_capacity((SIFT_CGORD_HDR + u64::from(nchunks) * SIFT_CGORD_DIRENT) as usize);
        for &w in &hdr {
            head_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let body_base = (SIFT_CGORD_HDR + u64::from(nchunks) * SIFT_CGORD_DIRENT) as u32;
        for d in &mut dir {
            d.off += body_base;
            head_bytes.extend_from_slice(&d.first.to_le_bytes());
            head_bytes.extend_from_slice(&d.off.to_le_bytes());
            head_bytes.extend_from_slice(&d.klen.to_le_bytes());
            head_bytes.extend_from_slice(&d.alen.to_le_bytes());
            head_bytes.extend_from_slice(&d.pad.to_le_bytes());
        }

        let head_si = (&raw mut out_ref.head).cast::<c_void>();
        let tail_si = (&raw mut out_ref.tail).cast::<c_void>();
        let _ = si_append(head_si, &head_bytes);
        let last_si = if !sink_file.is_null() {
            if !sink_mem.is_empty() {
                let mut eb = SiftErrBuf::zeroed();
                let _ =
                    sift_host_buffile_write(sink_file, sink_mem.as_ptr(), sink_mem.len(), &mut eb);
            }
            out_ref.file = sink_file;
            out_ref.flen = sink_len;
            tail_si
        } else {
            let _ = si_append(head_si, &sink_mem);
            head_si
        };

        let total_so_far = (out_ref.head.len as u64) + out_ref.flen + (out_ref.tail.len as u64);
        let rem = (total_so_far % 8) as usize;
        if rem != 0 {
            let zeros = [0u8; 8];
            let _ = si_append(last_si, &zeros[..8 - rem]);
        }
        if let Some(sb) = strs {
            let _ = si_append(last_si, sb);
        }
        if grouped {
            if !gtab.is_empty() {
                let _ = si_append(last_si, &gtab);
            } else {
                let mut gbytes = Vec::with_capacity(gs.len() * 24);
                for g in &gs {
                    gbytes.extend_from_slice(&g.group.to_le_bytes());
                    gbytes.extend_from_slice(&g.vstart.to_le_bytes());
                    gbytes.extend_from_slice(&g.vcount.to_le_bytes());
                    gbytes.extend_from_slice(&g.nstart.to_le_bytes());
                    gbytes.extend_from_slice(&g.ncount.to_le_bytes());
                }
                let _ = si_append(last_si, &gbytes);
            }
        }
    }
}

unsafe fn ends_collect(
    src: *mut c_void,
    read_fn: SiftEntSrcReadFn,
    nvals: &mut u32,
    nnull: &mut u32,
    head: &mut u32,
    vtotal: &mut u32,
) -> Vec<OrdEnt> {
    let k = sift_cgord_ends() as usize;
    let nv = *nvals as usize;
    let l0 = nv - k - 1;
    let nn = (*nnull as usize).min(k);
    let mut first = vec![SiftEntC::default(); k + 1];
    let mut last = vec![SiftEntC::default(); k + 1];
    let mut nulls = vec![SiftEntC::default(); nn.max(1)];
    let mut blk = vec![SiftEntC::default(); SIFT_ESET_BLOCK];

    let mut at = 0usize;
    while at < nv {
        let m = SIFT_ESET_BLOCK.min(nv - at);
        // SAFETY: reads `m` entries from caller's `SiftEntSrc`.
        let _ = unsafe { read_fn(src, blk.as_mut_ptr(), m as u32) };
        for i in 0..m {
            if at + i <= k {
                first[at + i] = blk[i];
            }
            if at + i >= l0 {
                last[at + i - l0] = blk[i];
            }
        }
        at += m;
    }
    if nn > 0 {
        // SAFETY: reads `nn` null entries.
        let _ = unsafe { read_fn(src, nulls.as_mut_ptr(), nn as u32) };
    }
    let mut h = k;
    let mut s = nv - k;
    while h > 0 && first[h - 1].key == first[h].key {
        h -= 1;
    }
    while s < nv && last[s - 1 - l0].key == last[s - l0].key {
        s += 1;
    }
    let mut ent = Vec::with_capacity(h + (nv - s) + nn);
    for item in &first[..h] {
        ent.push(OrdEnt {
            group: 0,
            key: item.key,
            code: item.code,
        });
    }
    for i in s..nv {
        ent.push(OrdEnt {
            group: 0,
            key: last[i - l0].key,
            code: last[i - l0].code,
        });
    }
    for item in &nulls[..nn] {
        ent.push(OrdEnt {
            group: 0,
            key: 0,
            code: item.code,
        });
    }
    *vtotal = nv as u32;
    *head = h as u32;
    *nvals = (h + (nv - s)) as u32;
    *nnull = nn as u32;
    ent
}

/// Rust backing for `sift_cgord_build` (`src/col/f1/gorder/gorder.h`).
///
/// # Safety
/// `src`, `read_fn`, and `out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cgord_build(
    src: *mut c_void,
    read_fn: SiftEntSrcReadFn,
    mut nvals: u32,
    mut nnull: u32,
    dense: bool,
    ends: bool,
    layout: c_int,
    out: *mut SiftBlobC,
) {
    let mut head = 0u32;
    let mut vtotal = 0u32;
    let ent = if ends && nvals > 2 * sift_cgord_ends() {
        // SAFETY: `src` and `read_fn` are valid.
        Some(unsafe { ends_collect(src, read_fn, &mut nvals, &mut nnull, &mut head, &mut vtotal) })
    } else {
        None
    };
    let eff_layout = if dense
        && vtotal == 0
        && nvals > 8 * sift_cgord_ends()
        && sift_cgord_rows() == SIFT_CGORD_ROWS_FINE
    {
        layout
    } else {
        SIFT_CGORD_L_WHOLE
    };
    // SAFETY: caller upholds preconditions.
    unsafe {
        build_block(
            ent,
            src,
            Some(read_fn),
            nvals,
            nnull,
            0,
            false,
            dense,
            out,
            0,
            None,
            0,
            head,
            vtotal,
            eff_layout,
            ptr::null(),
        );
    }
}

/// # Safety
/// All input slices must match their documented lengths; `out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cgord_build_grouped(
    key: *const i64,
    tid: *const u64,
    group: *const i64,
    ok: *const u8,
    n: u32,
    nvals: u32,
    ntid: *const u64,
    ngroup: *const i64,
    nok: *const u8,
    nn: u32,
    nnull: u32,
    gcol: c_int,
    dense: bool,
    layout: c_int,
    plain: *const SiftCGOrdPlainC,
    out: *mut SiftBlobC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ent = Vec::with_capacity((nvals + nnull) as usize);
        for i in 0..(n as usize) {
            if *ok.add(i) != 0 {
                ent.push(OrdEnt {
                    group: *group.add(i),
                    key: *key.add(i),
                    code: cpoint_tid_code(*tid.add(i)),
                });
            }
        }
        for i in 0..(nn as usize) {
            if *nok.add(i) != 0 {
                ent.push(OrdEnt {
                    group: *ngroup.add(i),
                    key: 0,
                    code: cpoint_tid_code(*ntid.add(i)),
                });
            }
        }
        let eff_layout = if dense
            && nvals > 8 * sift_cgord_ends()
            && sift_cgord_rows() == SIFT_CGORD_ROWS_FINE
        {
            layout
        } else {
            SIFT_CGORD_L_WHOLE
        };

        build_block(
            Some(ent),
            ptr::null_mut(),
            None,
            nvals,
            nnull,
            gcol,
            true,
            dense,
            out,
            0,
            None,
            0,
            0,
            0,
            eff_layout,
            if dense { plain } else { ptr::null() },
        );
    }
}

/// Rust backing for `sift_cgord_build_text` (`src/col/f1/gorder/gorder.h`).
///
/// # Safety
/// `src`, `read_fn`, `d`, `order` (`d.n` entries), and `out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cgord_build_text(
    src: *mut c_void,
    read_fn: SiftEntSrcReadFn,
    nvals: u32,
    nnull: u32,
    d: *const SiftCDictC,
    collid: u32,
    order: *const u32,
    dense: bool,
    perm: bool,
    out: *mut SiftBlobC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() || order.is_null() || out.is_null() {
            return;
        }
        let dr = &*d;
        let nstr = dr.n;
        let ord_slice = core::slice::from_raw_parts(order, nstr as usize);
        let mut strs = Vec::new();
        if perm {
            let bits = perm_bits(nstr);
            strs.extend_from_slice(&nstr.to_le_bytes());
            strs.extend_from_slice(&bits.to_le_bytes());
            strs.extend_from_slice(&0u32.to_le_bytes());
            strs.extend_from_slice(&0u32.to_le_bytes());
            pack_u32_bits(&mut strs, ord_slice, bits);
        } else {
            let nblk = nstr.div_ceil(SIFT_CGORD_STR_BLK) as usize;
            let mut boff = vec![0u32; nblk + 1];
            let mut body = Vec::new();
            let mut prev: &[u8] = &[];
            for (r, &code) in ord_slice.iter().enumerate() {
                let mut slen = 0u32;
                let sp = sift_cdict_str(d, code, &mut slen);
                let cur = opt_slice(sp.cast::<u8>(), slen as usize);
                let shared = if r % (SIFT_CGORD_STR_BLK as usize) == 0 {
                    boff[r / (SIFT_CGORD_STR_BLK as usize)] = body.len() as u32;
                    0usize
                } else {
                    cur.iter()
                        .zip(prev.iter())
                        .take_while(|(a, b)| a == b)
                        .count()
                };
                put_varint(&mut body, shared as u64);
                put_varint(&mut body, (cur.len() - shared) as u64);
                body.extend_from_slice(&cur[shared..]);
                prev = cur;
            }
            boff[nblk] = body.len() as u32;
            strs.extend_from_slice(&nstr.to_le_bytes());
            strs.extend_from_slice(&SIFT_CGORD_STR_BLK.to_le_bytes());
            strs.extend_from_slice(&(nblk as u32).to_le_bytes());
            strs.extend_from_slice(&0u32.to_le_bytes());
            let base = 16 + ((nblk + 1) as u32) * 4;
            for &o in &boff {
                strs.extend_from_slice(&(o + base).to_le_bytes());
            }
            strs.extend_from_slice(&body);
        }
        pad8(&mut strs);

        build_block(
            None,
            src,
            Some(read_fn),
            nvals,
            nnull,
            0,
            false,
            dense,
            out,
            collid,
            Some(&strs),
            if perm {
                SIFT_CGORD_VERSION_TEXTPERM
            } else {
                SIFT_CGORD_VERSION_TEXT
            },
            0,
            0,
            SIFT_CGORD_L_WHOLE,
            ptr::null(),
        );
    }
}
