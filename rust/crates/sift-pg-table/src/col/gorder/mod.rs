pub mod chunks;
pub mod dec;
pub mod meta;
pub mod read;
pub mod seek;
use crate::col::dict::SiftCDictC;
use crate::col::dict_order::sift_cdict_str;
use crate::col::dict_ser::{pack_u32_bits, perm_bits};
use crate::col::gorder::chunks::{
    OrdEnt, SIFT_CGORD_POS_MAX_GAP, compact_smaller, cpoint_tid_code, encode_plain_chunk, pad8,
    pos_smaller, seek_upgrade,
};
use crate::col::gorder::meta::{
    SIFT_CGORD_L_COMPACT, SIFT_CGORD_L_WHOLE, sift_cgord_ends, sift_cgord_rows,
};
use crate::col::gorder::read::{
    SIFT_CGORD_DIRENT, SIFT_CGORD_HDR, SIFT_CGORD_MAGIC, SIFT_CGORD_ROWS_FINE, SIFT_CGORD_STR_BLK,
    SIFT_CGORD_VERSION, SIFT_CGORD_VERSION_COMPACT, SIFT_CGORD_VERSION_GROUP,
    SIFT_CGORD_VERSION_GROUPQ, SIFT_CGORD_VERSION_TEXT, SIFT_CGORD_VERSION_TEXTPERM,
};
use crate::col::gorder::seek::{SiftCGOrdGrpC, encode_grp_pack_vec};
use crate::host_helpers::{host_limit, si_append};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::varint::put_varint;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf};
use sift_codec::CcPolicy;
use sift_pg_base::abi::consts::SIFT_GQ_Q;
use sift_pg_base::c::{sift_host_buffile_create_temp, sift_host_buffile_write};
use sift_pg_base::guard::opt_slice;
pub use sift_pg_col::host::types::StringInfoDataC;
pub const SIFT_ESET_BLOCK: usize = 512;
/// C-ABI mirror of `SiftEnt` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEntC {
    pub key: i64,
    pub code: u64,
}
pub type SiftEntSrcReadFn = unsafe fn(src: *mut c_void, out: *mut SiftEntC, m: u32) -> u32;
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
    let mut off = from;
    for run in ent[from..from + n].chunk_by(|a, b| a.group == b.group) {
        let mut g = SiftCGOrdGrpC {
            group: run[0].group,
            ..crate::col::gorder::seek::SiftCGOrdGrpC::default()
        };
        if nulls {
            g.nstart = off as u32;
            g.ncount = run.len() as u32;
        } else {
            g.vstart = off as u32;
            g.vcount = run.len() as u32;
        }
        out.push(g);
        off += run.len();
    }
    out
}
fn entry_positions(plain: &SiftCGOrdPlainC, ent: &[OrdEnt]) -> Vec<i64> {
    unsafe {
        let (nvals, nnull) = (plain.nvals as usize, plain.nnull as usize);
        let mut pe = Vec::with_capacity(nvals + nnull);
        for (&key, &tid) in opt_slice(plain.key, nvals)
            .iter()
            .zip(opt_slice(plain.tid, nvals))
        {
            pe.push(OrdEnt {
                group: 0,
                key,
                code: cpoint_tid_code(tid),
            });
        }
        for &tid in opt_slice(plain.ntid, nnull) {
            pe.push(OrdEnt {
                group: 0,
                key: 0,
                code: cpoint_tid_code(tid),
            });
        }
        sift_host::sort::sort_unstable(&mut pe[..nvals]);
        sift_host::sort::sort_unstable(&mut pe[nvals..]);
        for (idx, item) in pe.iter_mut().enumerate() {
            item.group = idx as i64;
        }
        sift_host::sort::sort_unstable_by_key(&mut pe[..], |x| x.code);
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
struct BlockBuildSource {
    ent: Option<Vec<OrdEnt>>,
    src: *mut u8,
    read_fn: Option<SiftEntSrcReadFn>,
    nvals: u32,
    nnull: u32,
    gcol: c_int,
    grouped: bool,
    dense: bool,
}
struct BlockBuildMeta<'a> {
    collid: u32,
    strs: Option<&'a [u8]>,
    strver: u32,
    head: u32,
    vtotal: u32,
    layout: c_int,
    plain: *const SiftCGOrdPlainC,
}
unsafe fn build_block(
    source: BlockBuildSource,
    meta: BlockBuildMeta<'_>,
    mut blob: ptr::NonNull<SiftBlobC>,
) {
    let BlockBuildSource {
        mut ent,
        src,
        read_fn,
        nvals,
        nnull,
        gcol,
        grouped,
        dense,
    } = source;
    let BlockBuildMeta {
        collid,
        strs,
        strver,
        head,
        vtotal,
        layout,
        plain,
    } = meta;
    unsafe {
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
            sift_host::sort::sort_unstable(&mut ev[..nvals as usize]);
            sift_host::sort::sort_unstable(&mut ev[nvals as usize..]);
        }
        let mut gs: Vec<SiftCGOrdGrpC> = Vec::new();
        let mut gtab: Vec<u8> = Vec::new();
        let mut pv: Option<Vec<i64>> = None;
        if grouped && let Some(ref ev) = ent {
            let gv = group_runs(ev, 0, nvals as usize, false);
            let gn = group_runs(ev, nvals as usize, nnull as usize, true);
            let (mut gv_s, mut gn_s) = (gv.as_slice(), gn.as_slice());
            loop {
                match (gv_s.first(), gn_s.first()) {
                    (Some(&v), Some(&n)) if v.group < n.group => {
                        gs.push(v);
                        gv_s = &gv_s[1..];
                    }
                    (Some(&v), Some(&n)) if n.group < v.group => {
                        gs.push(n);
                        gn_s = &gn_s[1..];
                    }
                    (Some(&v), Some(&n)) => {
                        let mut merged = v;
                        merged.nstart = n.nstart;
                        merged.ncount = n.ncount;
                        gs.push(merged);
                        gv_s = &gv_s[1..];
                        gn_s = &gn_s[1..];
                    }
                    (Some(_), None) => {
                        gs.extend_from_slice(gv_s);
                        break;
                    }
                    (None, Some(_)) => {
                        gs.extend_from_slice(gn_s);
                        break;
                    }
                    (None, None) => break,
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
        let mem_limit = blob.as_ref().mem;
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
                let _ = rf(src.cast(), es.as_mut_ptr(), m as u32);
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
                    (dense, layout == SIFT_CGORD_L_COMPACT),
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
                    let mut eb = SiftErrBuf::default();
                    let _ = sift_host_buffile_create_temp(false, &mut sink_file, &mut eb);
                }
                if !sink_file.is_null() {
                    let mut eb = SiftErrBuf::default();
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
        let out = blob.as_ptr();
        let head_si: *mut u8 = (&raw mut (*out).head).cast();
        let _ = si_append(head_si.cast(), &head_bytes);
        let last_si = if !sink_file.is_null() {
            if !sink_mem.is_empty() {
                let mut eb = SiftErrBuf::default();
                let _ =
                    sift_host_buffile_write(sink_file, sink_mem.as_ptr(), sink_mem.len(), &mut eb);
            }
            let output = blob.as_mut();
            output.file = sink_file;
            output.flen = sink_len;
            (&raw mut output.tail).cast()
        } else {
            let _ = si_append(head_si.cast(), &sink_mem);
            head_si
        };
        let out_ref = blob.as_ref();
        let total_so_far = (out_ref.head.len as u64) + out_ref.flen + (out_ref.tail.len as u64);
        let rem = (total_so_far % 8) as usize;
        if rem != 0 {
            let zeros = [0u8; 8];
            let _ = si_append(last_si.cast(), &zeros[..8 - rem]);
        }
        if let Some(sb) = strs {
            let _ = si_append(last_si.cast(), sb);
        }
        if grouped {
            if !gtab.is_empty() {
                let _ = si_append(last_si.cast(), &gtab);
            } else {
                let mut gbytes = Vec::with_capacity(gs.len() * 24);
                for g in &gs {
                    gbytes.extend_from_slice(&g.group.to_le_bytes());
                    gbytes.extend_from_slice(&g.vstart.to_le_bytes());
                    gbytes.extend_from_slice(&g.vcount.to_le_bytes());
                    gbytes.extend_from_slice(&g.nstart.to_le_bytes());
                    gbytes.extend_from_slice(&g.ncount.to_le_bytes());
                }
                let _ = si_append(last_si.cast(), &gbytes);
            }
        }
    }
}
unsafe fn ends_collect(
    src: *mut u8,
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
    for at in (0..nv).step_by(SIFT_ESET_BLOCK) {
        let m = SIFT_ESET_BLOCK.min(nv - at);
        let _ = unsafe { read_fn(src.cast(), blk.as_mut_ptr(), m as u32) };
        for i in 0..m {
            if at + i <= k {
                first[at + i] = blk[i];
            }
            if at + i >= l0 {
                last[at + i - l0] = blk[i];
            }
        }
    }
    if nn > 0 {
        let _ = unsafe { read_fn(src.cast(), nulls.as_mut_ptr(), nn as u32) };
    }
    let h = (0..k)
        .rev()
        .find(|&h| first[h].key != first[h + 1].key)
        .map_or(0, |h| h + 1);
    let s = (nv - k..nv)
        .find(|&s| last[s - 1 - l0].key != last[s - l0].key)
        .unwrap_or(nv);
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
#[derive(Debug)]
pub struct SiftRsCgordBuildArgs {
    pub src: *mut u8,
    pub read_fn: SiftEntSrcReadFn,
    pub nvals: u32,
    pub nnull: u32,
    pub dense: bool,
    pub ends: bool,
    pub layout: c_int,
    pub out: *mut SiftBlobC,
}
pub unsafe fn sift_rs_cgord_build(
    SiftRsCgordBuildArgs {
        src,
        read_fn,
        mut nvals,
        mut nnull,
        dense,
        ends,
        layout,
        out,
    }: SiftRsCgordBuildArgs,
) {
    let mut head = 0u32;
    let mut vtotal = 0u32;
    let ent = if ends && nvals > 2 * sift_cgord_ends() {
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
    unsafe {
        let Some(blob) = ptr::NonNull::new(out) else {
            return;
        };
        build_block(
            BlockBuildSource {
                ent,
                src,
                read_fn: Some(read_fn),
                nvals,
                nnull,
                gcol: 0,
                grouped: false,
                dense,
            },
            BlockBuildMeta {
                collid: 0,
                strs: None,
                strver: 0,
                head,
                vtotal,
                layout: eff_layout,
                plain: ptr::null(),
            },
            blob,
        );
    }
}
#[derive(Debug)]
pub struct SiftCgordBuildGroupedArgs {
    pub key: *const i64,
    pub tid: *const u64,
    pub group: *const i64,
    pub ok: *const u8,
    pub n: u32,
    pub nvals: u32,
    pub ntid: *const u64,
    pub ngroup: *const i64,
    pub nok: *const u8,
    pub nn: u32,
    pub nnull: u32,
    pub gcol: c_int,
    pub dense: bool,
    pub layout: c_int,
    pub plain: *const SiftCGOrdPlainC,
    pub out: *mut SiftBlobC,
}
pub unsafe fn sift_cgord_build_grouped(
    SiftCgordBuildGroupedArgs {
        key,
        tid,
        group,
        ok,
        n,
        nvals,
        ntid,
        ngroup,
        nok,
        nn,
        nnull,
        gcol,
        dense,
        layout,
        plain,
        out,
    }: SiftCgordBuildGroupedArgs,
) {
    unsafe {
        let mut ent = Vec::with_capacity((nvals + nnull) as usize);
        for (i, &valid) in opt_slice(ok, n as usize).iter().enumerate() {
            if valid != 0 {
                ent.push(OrdEnt {
                    group: *group.add(i),
                    key: *key.add(i),
                    code: cpoint_tid_code(*tid.add(i)),
                });
            }
        }
        for (i, &valid) in opt_slice(nok, nn as usize).iter().enumerate() {
            if valid != 0 {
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
        let Some(blob) = ptr::NonNull::new(out) else {
            return;
        };
        build_block(
            BlockBuildSource {
                ent: Some(ent),
                src: ptr::null_mut(),
                read_fn: None,
                nvals,
                nnull,
                gcol,
                grouped: true,
                dense,
            },
            BlockBuildMeta {
                collid: 0,
                strs: None,
                strver: 0,
                head: 0,
                vtotal: 0,
                layout: eff_layout,
                plain: if dense { plain } else { ptr::null() },
            },
            blob,
        );
    }
}
#[derive(Debug)]
pub struct SiftRsCgordBuildTextArgs {
    pub src: *mut u8,
    pub read_fn: SiftEntSrcReadFn,
    pub nvals: u32,
    pub nnull: u32,
    pub d: *const SiftCDictC,
    pub collid: u32,
    pub order: *const u32,
    pub dense: bool,
    pub perm: bool,
    pub out: *mut SiftBlobC,
}
pub unsafe fn sift_rs_cgord_build_text(
    SiftRsCgordBuildTextArgs {
        src,
        read_fn,
        nvals,
        nnull,
        d,
        collid,
        order,
        dense,
        perm,
        out,
    }: SiftRsCgordBuildTextArgs,
) {
    unsafe {
        let Some(blob) = ptr::NonNull::new(out) else {
            return;
        };
        if d.is_null() || order.is_null() {
            return;
        }
        let dr = &*d;
        let nstr = dr.n;
        let ord_slice = opt_slice(order, nstr as usize);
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
            BlockBuildSource {
                ent: None,
                src,
                read_fn: Some(read_fn),
                nvals,
                nnull,
                gcol: 0,
                grouped: false,
                dense,
            },
            BlockBuildMeta {
                collid,
                strs: Some(&strs),
                strver: if perm {
                    SIFT_CGORD_VERSION_TEXTPERM
                } else {
                    SIFT_CGORD_VERSION_TEXT
                },
                head: 0,
                vtotal: 0,
                layout: SIFT_CGORD_L_WHOLE,
                plain: ptr::null(),
            },
            blob,
        );
    }
}

sift_pg_base::from_zeros!(SiftBlobC);
