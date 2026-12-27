//! C-ABI FFI exports for `SKP2` skip-index join & budget-enforced merging
//! (`src/col/skip/join.c`), backed by `sift_granule::skip`.

use core::ffi::c_int;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::{
    SKIP_DESC_EXPLICIT, SKIP_GRAN_NONE, SKIP_MAGIC, SKIP_VERSION, SkipColDesc, SkipIndexHeader,
    SkipIndexReader, skip_param_joins,
};

use crate::f2::storage::codec::core::export_vec_buf;
use crate::f2::storage::common::corrupt_data;
#[derive(Copy, Clone)]
struct JoinKey {
    col: u16,
    kind: u8,
    flags: u8,
    param: u16,
    seq: u32,
}

/// Joins `n` per-part `SEC_SKIP_INDEX` sections in granule order, enforcing
/// `(auto_cap, exp_cap, off_max)` budget caps identically to `src/col/skip/join.c`.
///
/// # Safety
/// `secs`, `sec_lens`, and `ngranules` each hold `n` entries; each non-null `secs[i]`
/// holds `sec_lens[i]` readable bytes; `wrote_out` and `out_*` are writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_skip_join(
    secs: *const *const u8,
    sec_lens: *const u64,
    ngranules: *const u32,
    n: c_int,
    ncols: u32,
    auto_cap: u64,
    exp_cap: u64,
    off_max: u64,
    wrote_out: &mut bool,
    out_ptr: &mut *mut u8,
    out_len: &mut usize,
    out_cap: &mut usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            *wrote_out = false;
            if n <= 0 || secs.is_null() || sec_lens.is_null() || ngranules.is_null() {
                export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
                return Ok(());
            }
            let n_parts = n as usize;
            let (sec_ptrs, lens, ngs) = (
                slice::from_raw_parts(secs, n_parts),
                slice::from_raw_parts(sec_lens, n_parts),
                slice::from_raw_parts(ngranules, n_parts),
            );

            let mut total_ng = 0u64;
            let mut any = false;
            let mut readers: Vec<Option<(&[u8], SkipIndexReader<'_>)>> =
                Vec::with_capacity(n_parts);
            let mut keys: Vec<JoinKey> = Vec::new();

            for i in 0..n_parts {
                total_ng += u64::from(ngs[i]);
                if sec_ptrs[i].is_null() || lens[i] == 0 {
                    readers.push(None);
                    continue;
                }
                any = true;
                let bytes = slice::from_raw_parts(sec_ptrs[i], lens[i] as usize);
                let r = SkipIndexReader::open(bytes, ncols as usize, ngs[i])?;
                for d in r.descriptors() {
                    let seq = keys.len() as u32;
                    keys.push(JoinKey {
                        col: d.col,
                        kind: d.kind,
                        flags: d.flags,
                        param: d.param,
                        seq,
                    });
                }
                readers.push(Some((bytes, r)));
            }
            if !any || total_ng == 0 {
                export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
                return Ok(());
            }
            let total_ng_usize = usize::try_from(total_ng)
                .map_err(|_| corrupt_data("skip join granule count overflow"))?;

            keys.sort_by(|a, b| {
                a.col
                    .cmp(&b.col)
                    .then(a.kind.cmp(&b.kind))
                    .then(a.seq.cmp(&b.seq))
            });
            let mut dedup: Vec<JoinKey> = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(last) = dedup.last_mut()
                    && last.col == k.col
                    && last.kind == k.kind
                {
                    last.flags |= k.flags;
                } else {
                    dedup.push(k);
                }
            }

            let nkeys = dedup.len();
            let at = (SkipIndexHeader::SIZE + nkeys * SkipColDesc::SIZE) as u64;
            let meta = (((total_ng + 1) * 4 + total_ng) + 7) & !7;
            let mut auto_used = 0u64;
            let mut kept_descs: Vec<SkipColDesc> = Vec::with_capacity(nkeys);
            let mut body: Vec<u8> = Vec::new();

            let mut off = vec![0u32; total_ng_usize + 1];
            let mut flags = vec![0u8; total_ng_usize];

            for k in &dedup {
                let is_exp = (k.flags & SKIP_DESC_EXPLICIT) != 0;
                let body_len = body.len() as u64;
                let limit = if is_exp {
                    if at + body_len + meta > exp_cap {
                        continue;
                    }
                    exp_cap - (at + body_len + meta)
                } else {
                    if at + auto_used + meta > auto_cap
                        || at + body_len + meta > off_max
                        || at + body_len + meta > exp_cap
                    {
                        continue;
                    }
                    (auto_cap - (at + auto_used + meta))
                        .min(off_max.min(exp_cap) - (at + body_len + meta))
                };

                let mut data: Vec<u8> = Vec::new();
                let mut g0 = 0usize;
                let mut fit = true;
                off[0] = 0;

                for (i, r_opt) in readers.iter().enumerate() {
                    let ng = ngs[i] as usize;
                    let matched_entry = r_opt.as_ref().and_then(|(bytes, r)| {
                        r.descriptors()
                            .iter()
                            .find(|d| {
                                d.col == k.col
                                    && d.kind == k.kind
                                    && skip_param_joins(k.kind, k.param, d.param)
                            })
                            .map(|d| (*bytes, *d))
                    });

                    if let Some((bytes, desc)) = matched_entry {
                        let meta_off = desc.meta_off as usize;
                        let data_off = desc.data_off as usize;
                        let flags_off = meta_off + (ng + 1) * 4;
                        for g in 0..ng {
                            let o0_at = meta_off + g * 4;
                            let o1_at = o0_at + 4;
                            let o0 = u32::from_le_bytes([
                                bytes[o0_at],
                                bytes[o0_at + 1],
                                bytes[o0_at + 2],
                                bytes[o0_at + 3],
                            ]) as usize;
                            let o1 = u32::from_le_bytes([
                                bytes[o1_at],
                                bytes[o1_at + 1],
                                bytes[o1_at + 2],
                                bytes[o1_at + 3],
                            ]) as usize;
                            let gflag = bytes[flags_off + g];
                            if o1 < o0 || data_off + o1 > bytes.len() {
                                return Err(corrupt_data("skip index payload out of bounds"));
                            }
                            let payload = &bytes[data_off + o0..data_off + o1];
                            if data.len() as u64 + payload.len() as u64 > limit {
                                fit = false;
                                break;
                            }
                            data.extend_from_slice(payload);
                            flags[g0 + g] = gflag;
                            off[g0 + g + 1] = data.len() as u32;
                        }
                        if !fit {
                            break;
                        }
                    } else {
                        for g in 0..ng {
                            flags[g0 + g] = SKIP_GRAN_NONE;
                            off[g0 + g + 1] = data.len() as u32;
                        }
                    }
                    g0 += ng;
                }
                while (data.len() & 7) != 0 {
                    data.push(0);
                }
                let data_len = data.len() as u64;
                let fits_budget = if is_exp {
                    at + body_len + meta + data_len <= exp_cap
                } else {
                    at + auto_used + meta + data_len <= auto_cap
                        && at + body_len + meta + data_len <= off_max
                        && at + body_len + meta + data_len <= exp_cap
                };
                if !fit || !fits_budget {
                    continue;
                }
                if !is_exp {
                    auto_used += meta + data_len;
                }
                kept_descs.push(SkipColDesc {
                    col: k.col,
                    kind: k.kind,
                    flags: k.flags,
                    param: k.param,
                    pad: 0,
                    meta_off: (at + body_len) as u32,
                    data_off: (at + body_len + meta) as u32,
                });
                for &o in &off {
                    body.extend_from_slice(&o.to_le_bytes());
                }
                body.extend_from_slice(&flags);
                while (body.len() & 7) != 0 {
                    body.push(0);
                }
                body.extend_from_slice(&data);
            }

            if kept_descs.is_empty() {
                export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
                return Ok(());
            }

            let shift = ((nkeys - kept_descs.len()) * SkipColDesc::SIZE) as u32;
            for d in &mut kept_descs {
                d.meta_off -= shift;
                d.data_off -= shift;
            }
            let hdr = SkipIndexHeader {
                magic: SKIP_MAGIC,
                version: SKIP_VERSION,
                flags: 0,
                nentries: kept_descs.len() as u32,
                ngranules: total_ng as u32,
                reserved: [0; 4],
            };
            let mut out = Vec::with_capacity(
                SkipIndexHeader::SIZE + kept_descs.len() * SkipColDesc::SIZE + body.len(),
            );
            out.extend_from_slice(&hdr.to_bytes());
            for d in &kept_descs {
                out.extend_from_slice(&d.to_bytes());
            }
            out.extend_from_slice(&body);
            *wrote_out = true;
            export_vec_buf(out, out_ptr, out_len, out_cap);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
