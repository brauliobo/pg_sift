use crate::f2::storage::common::{raw_slice, raw_slice_mut};
use crate::storage::build::stream::*;
use sift_granule::granule_algo::{SkipIntCompact, analyze_skip_int_col, collect_str_trigrams, skip_gen_tab_insert};
use sift_granule::skip::skip_hash_trigram;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub(super) fn skip_stream_ensure_gcap(s: &mut CSkipStreamCol, need: u32) -> Result<(), SiftError> {
    unsafe {
        if s.gcap >= need {
            return Ok(());
        }
        let (old_c, new_c) = (s.gcap as usize, need as usize);
        let mut eb = SiftErrBuf::default();
        s.plen = if !s.plen.is_null() {
            let p = sift_host_realloc(s.plen.cast(), ptr::null_mut(), new_c * 4, &mut eb);
            if p.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            p.cast()
        } else {
            scope_alloc(new_c * 4, true)?.leak().as_mut_ptr().cast()
        };
        s.flags = if !s.flags.is_null() {
            let p = sift_host_realloc(s.flags.cast(), ptr::null_mut(), new_c, &mut eb);
            if p.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            p.cast()
        } else {
            scope_alloc(new_c, false)?.leak().as_mut_ptr().cast()
        };
        let plen = opt_slice_mut(s.plen, new_c);
        if old_c > 0 {
            plen[old_c..].fill(0);
        }
        opt_slice_mut(s.flags, new_c)[old_c..].fill(SIFT_SKIP_GRAN_NONE);
        s.gcap = need;
        Ok(())
    }
}
pub(super) fn skip_stream_of(w: &mut StreamWriter<'_>, col: usize, kind: u8, param: u16) -> Result<usize, SiftError> {
    let slot = col * (SIFT_SKIP_NKINDS + 1) + kind as usize;
    unsafe {
        let sidx = opt_slice(w.skip_sidx, slot + 1)[slot];
        let gcap = w.gcap;
        if sidx >= 0 {
            let idx = sidx as usize;
            let streams = opt_slice_mut(w.skip_streams, w.skip_cap as usize);
            skip_stream_ensure_gcap(&mut streams[idx], gcap)?;
            return Ok(idx);
        }
        let (n, cap) = (w.nskip_streams, w.skip_cap);
        if n == cap {
            let ncap = (cap * 2).max(16);
            let bytes = (ncap as usize) * core::mem::size_of::<CSkipStreamCol>();
            let mut eb = SiftErrBuf::default();
            let arr = if !w.skip_streams.is_null() {
                let p = sift_host_realloc(w.skip_streams.cast(), ptr::null_mut(), bytes, &mut eb);
                if p.is_null() {
                    return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                }
                p.cast()
            } else {
                scope_alloc(bytes, false)?.leak().as_mut_ptr().cast()
            };
            w.skip_streams = arr;
            w.skip_cap = ncap;
        }
        let idx = n as usize;
        let streams = opt_slice_mut(w.skip_streams, w.skip_cap as usize);
        streams[idx] = CSkipStreamCol {
            col: col as u16,
            kind,
            is_explicit: false,
            param,
            _pad0: 0,
            data: <CPartBuf as FromZeros>::new_zeroed(),
            plen: ptr::null_mut(),
            flags: ptr::null_mut(),
            gcap: 0,
            _pad1: 0,
        };
        skip_stream_ensure_gcap(&mut streams[idx], gcap)?;
        opt_slice_mut(w.skip_sidx, slot + 1)[slot] = n;
        w.nskip_streams = n + 1;
        Ok(idx)
    }
}
pub(super) fn skip_put(
    w: &mut StreamWriter<'_>,
    sidx: usize,
    g: u32,
    payload: &[u8],
    is_explicit: bool,
) -> Result<(), SiftError> {
    let len = payload.len() as u32;
    unsafe {
        let gcap = w.gcap.max(1) as u64;
        let s = &mut opt_slice_mut(w.skip_streams, w.skip_cap as usize)[sidx];
        let meta = if s.data.len == 0 {
            maxalign_u64((gcap + 1) * 4 + gcap) + core::mem::size_of::<CSkipColDesc>() as u64
        } else {
            0
        };
        opt_slice_mut(s.flags, s.gcap as usize)[g as usize] = SIFT_SKIP_GRAN_PRESENT;
        opt_slice_mut(s.plen, s.gcap as usize)[g as usize] = len;
        sift_pg_base::host_result!(sift_r3_part_buf_append(&mut s.data, payload))?;
        if is_explicit {
            s.is_explicit = true;
            w.skip_explicit_bytes += (len as u64) + meta;
        } else {
            w.skip_filter_bytes += (len as u64) + meta;
        }
        Ok(())
    }
}
#[inline]
pub(super) fn skip_auto_room(w: &StreamWriter<'_>, stream_cap: u64) -> bool {
    let (fb, eb) = (w.skip_filter_bytes, w.skip_explicit_bytes);
    fb < stream_cap && fb + eb < SIFT_AUX_SKIP_AGG_CAP
}
pub(super) fn skip_distinct_hashes(
    w: &mut StreamWriter<'_>,
    c: &CColIn,
    n: usize,
    cap: usize,
    r_cur: &mut usize,
    nd: &mut usize,
) -> usize {
    unsafe {
        let (cur_g, tab, tgen, isnull_opt) = {
            let g = if *r_cur == 0 {
                w.skip_gen = w.skip_gen.wrapping_add(1);
                w.skip_gen
            } else {
                w.skip_gen
            };
            (
                g,
                raw_slice_mut(w.skip_tab, SKIP_TAB_N),
                raw_slice_mut(w.skip_tab_gen, SKIP_TAB_N),
                if c.isnull.is_null() { None } else { Some(raw_slice(c.isnull, n)) },
            )
        };
        let ivals = if c.kind == SIFT_CELL_INT as i32 { opt_slice(c.i, n) } else { &[] };
        let strs = if !c.s.is_null() { opt_slice(c.s, n) } else { &[] };
        let slens = if !c.s.is_null() { opt_slice(c.slen, n) } else { &[] };
        let dcodes = if c.kind != SIFT_CELL_INT as i32 && c.s.is_null() { opt_slice(c.dcode, n) } else { &[] };
        let (pd_p, pd_len) = if !dcodes.is_empty() {
            let pd = &*c.pdict.cast::<CR3DictEnc>();
            (opt_slice(pd.p, pd.n as usize), opt_slice(pd.len, pd.n as usize))
        } else {
            (&[][..], &[][..])
        };
        while *r_cur < n && *nd <= cap {
            let r = *r_cur;
            *r_cur += 1;
            if isnull_opt.is_some_and(|nu| nu[r]) {
                continue;
            }
            let h = if c.kind == SIFT_CELL_INT as i32 {
                sift_sbbf_hash_i64(ivals[r]) | 1
            } else if !strs.is_empty() {
                sift_sbbf_hash_bytes(strs[r].cast(), slens[r]) | 1
            } else {
                let dc = dcodes[r] as usize;
                sift_sbbf_hash_bytes(pd_p[dc].cast(), pd_len[dc]) | 1
            };
            if skip_gen_tab_insert(tab, tgen, cur_g, h) {
                *nd += 1;
            }
        }
        *nd
    }
}
pub(super) fn skip_put_exact(w: &mut StreamWriter<'_>, sidx: usize, g: u32, vals: &[u64]) -> Result<(), SiftError> {
    let mut buf = [0u8; 8 + SIFT_SKIP_EXACT_MAX * 8];
    let n = vals.len() as u32;
    buf[0..4].copy_from_slice(&n.to_ne_bytes());
    for (i, &v) in vals.iter().enumerate() {
        buf[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_ne_bytes());
    }
    skip_put(w, sidx, g, &buf[..(8 + n * 8) as usize], false)
}
pub(super) fn skip_put_unsaturated(
    w: &mut StreamWriter<'_>,
    sidx: usize,
    g: u32,
    blocks: &[u8],
    is_explicit: bool,
) -> Result<(), SiftError> {
    let set: u64 = blocks
        .chunks_exact(8)
        .map(|c| u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]).count_ones() as u64)
        .sum();
    if set * 100 < (blocks.len() as u64) * 8 * SIFT_SKIP_SATURATED_PCT {
        skip_put(w, sidx, g, blocks, is_explicit)?;
    }
    Ok(())
}
pub(super) fn skip_add_trigram(
    w: &mut StreamWriter<'_>,
    c: usize,
    g: u32,
    col: &CColIn,
    cnt: usize,
) -> Result<(), SiftError> {
    unsafe {
        let tab_n = 32768usize;
        let (tri_tab, tris, isnull_opt) = {
            let tt = w.skip_tri_tab;
            if tt.is_null() || w.skip_explicit_bytes >= SIFT_AUX_EXPLICIT_SKIP_CAP {
                return Ok(());
            }
            (
                raw_slice_mut(tt, tab_n),
                raw_slice_mut(w.skip_tris, SIFT_TRIGRAM_SATURATE),
                if col.isnull.is_null() { None } else { Some(raw_slice(col.isnull, cnt)) },
            )
        };
        tri_tab.fill(0);
        let strs = opt_slice(col.s, cnt);
        let slens = opt_slice(col.slen, cnt);
        let dcodes = if col.s.is_null() { opt_slice(col.dcode, cnt) } else { &[] };
        let (pd_p, pd_len) = if !dcodes.is_empty() {
            let pd = &*col.pdict.cast::<CR3DictEnc>();
            (opt_slice(pd.p, pd.n as usize), opt_slice(pd.len, pd.n as usize))
        } else {
            (&[][..], &[][..])
        };
        let mut nt = 0usize;
        for r in 0..cnt {
            if isnull_opt.is_some_and(|nu| nu[r]) {
                continue;
            }
            let bytes = if !strs.is_empty() {
                raw_slice(strs[r].cast::<u8>(), slens[r] as usize)
            } else {
                let dc = dcodes[r] as usize;
                raw_slice(pd_p[dc].cast::<u8>(), pd_len[dc] as usize)
            };
            if !collect_str_trigrams(bytes, tri_tab, tris, &mut nt, SIFT_TRIGRAM_SATURATE) {
                return Ok(());
            }
        }
        if nt == 0 {
            return Ok(());
        }
        let nb = SIFT_TRIGRAM_MAX_BLOCKS.min(sbbf_nblocks(nt as u32, SIFT_SBBF_BPK));
        let mut blocks = vec![0u8; (nb as usize) * SIFT_SBBF_BLOCK_BYTES];
        for &tri in &tris[..nt] {
            let h = skip_hash_trigram(tri);
            sift_sbbf_insert(blocks.as_mut_ptr().cast(), nb, h);
        }
        let sidx = skip_stream_of(w, c, SIFT_SKIP_TRIGRAM_SB, SIFT_SBBF_BPK as u16)?;
        skip_put_unsaturated(w, sidx, g, &blocks, true)
    }
}
pub(crate) fn sift_r3_stream_skip_add(
    w: &mut StreamWriter<'_>,
    g: u32,
    gcols: &[CColIn],
    cnt: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if !w.want_skip {
            return Ok(());
        }
        let f = &*w.rel_info;
        let shared = w.shared;
        let lead = if f.spec.nsort > 0 { i32::from(*f.spec.sort_cols) } else { -1 };
        let stream_cap = 65536u64.max((w.gdata_bytes + (1u64 << 20)) * SIFT_AUX_SKIP_COMP_PERMILLE / 1000);
        let dicts = shared.map(|sh| opt_slice(sh.dicts, gcols.len()));
        let skip_decl = opt_slice(f.spec.skip_decl, gcols.len());
        let cnt_u = cnt as usize;
        for (c, col) in gcols.iter().enumerate() {
            let dict = dicts.and_then(|ds| ds.get(c).copied()).unwrap_or(ptr::null_mut());
            let decl = skip_decl.get(c).copied().unwrap_or(0);
            let exp_bloom = (decl & SIFT_SKIP_DECL_BLOOM) != 0;
            let exp_trigram = (decl & SIFT_SKIP_DECL_TRIGRAM) != 0;
            let eligible = col.group1 == 0
                && col.eoff.is_null()
                && ((col.kind == SIFT_CELL_INT as i32
                    && matches!(col.hint, SIFT_CHINT_AUTO | SIFT_CHINT_NUM64 | SIFT_CHINT_BOOL))
                    || (col.kind == SIFT_CELL_STR as i32
                        && matches!(col.hint, SIFT_CHINT_AUTO | SIFT_CHINT_VIEW | SIFT_CHINT_UUID)));
            if !eligible {
                continue;
            }
            let isnull = (!col.isnull.is_null()).then(|| raw_slice(col.isnull, cnt_u));
            let nn = isnull.map_or(cnt_u, |nu| nu.iter().filter(|&&b| !b).count());
            if nn == 0 {
                continue;
            }
            let (mut exact_done, mut r_cur, mut nd_cur) = (false, 0usize, 0usize);
            if col.kind == SIFT_CELL_INT as i32 {
                let ivals = raw_slice(col.i, cnt_u);
                match analyze_skip_int_col(ivals, isnull, SIFT_SKIP_SPAN, SIFT_SKIP_EXACT_MAX) {
                    SkipIntCompact::Bitset64 { base, bits } => {
                        if skip_auto_room(w, SIFT_AUX_SKIP_AGG_CAP) {
                            let mut bs = [0u8; 16];
                            bs[..8].copy_from_slice(&base.to_ne_bytes());
                            bs[8..].copy_from_slice(&bits.to_ne_bytes());
                            let sidx = skip_stream_of(w, c, SIFT_SKIP_INT_BITSET64, 0)?;
                            skip_put(w, sidx, g, &bs, false)?;
                        }
                        exact_done = true;
                    }
                    SkipIntCompact::ExactSet(uvals) => {
                        if skip_auto_room(w, SIFT_AUX_SKIP_AGG_CAP) {
                            let sidx = skip_stream_of(w, c, SIFT_SKIP_EXACT_SET, 0)?;
                            skip_put_exact(w, sidx, g, &uvals)?;
                        }
                        exact_done = true;
                    }
                    SkipIntCompact::Empty | SkipIntCompact::TooMany => {}
                }
            } else if let Some(shared) = shared
                && !dict.is_null()
                && (*dict).n <= SIFT_SKIP_DICT_MAX
            {
                if skip_auto_room(w, SIFT_AUX_SKIP_AGG_CAP) {
                    let dn = (*dict).n;
                    let nwords = dn.div_ceil(64) as usize;
                    let mut bits = [0u64; (SIFT_SKIP_DICT_MAX / 64) as usize];
                    let dcodes = opt_slice(col.dcode, cnt_u);
                    let strs = if dcodes.is_empty() { opt_slice(col.s, cnt_u) } else { &[] };
                    let slens = if dcodes.is_empty() { opt_slice(col.slen, cnt_u) } else { &[] };
                    for r in 0..cnt_u {
                        if isnull.is_some_and(|nu| nu[r]) {
                            continue;
                        }
                        let code = if !dcodes.is_empty() {
                            dcodes[r]
                        } else {
                            shared_dict_code_impl(shared, c, opt_slice(strs[r].cast::<u8>(), slens[r] as usize))?
                        };
                        if code >= dn {
                            return Err(invalid_err("sift: dictionary code out of range in stream skip"));
                        }
                        bits[(code >> 6) as usize] |= 1u64 << (code & 63);
                    }
                    let sidx = skip_stream_of(w, c, SIFT_SKIP_DICT_BITSET, nwords as u16)?;
                    skip_put(w, sidx, g, opt_slice(bits.as_ptr().cast::<u8>(), nwords * 8), false)?;
                }
                exact_done = true;
            } else {
                let nd = skip_distinct_hashes(w, col, cnt_u, SIFT_SKIP_EXACT_MAX, &mut r_cur, &mut nd_cur);
                if nd <= SIFT_SKIP_EXACT_MAX {
                    if skip_auto_room(w, SIFT_AUX_SKIP_AGG_CAP) {
                        let mut h = [0u64; SIFT_SKIP_EXACT_MAX];
                        let mut nh = 0usize;
                        let cur_gen = w.skip_gen;
                        let tgen = raw_slice(w.skip_tab_gen, SKIP_TAB_N);
                        let tab = raw_slice(w.skip_tab, SKIP_TAB_N);
                        for (&tg, &tv) in tgen.iter().zip(tab.iter()) {
                            if nh >= SIFT_SKIP_EXACT_MAX {
                                break;
                            }
                            if tg == cur_gen {
                                h[nh] = tv;
                                nh += 1;
                            }
                        }
                        h[..nh].sort_unstable();
                        let sidx = skip_stream_of(w, c, SIFT_SKIP_EXACT_SET, SIFT_SKIP_EXACT_HASHES)?;
                        skip_put_exact(w, sidx, g, &h[..nh])?;
                    }
                    exact_done = true;
                }
            }
            if exp_trigram && col.kind == SIFT_CELL_STR as i32 {
                skip_add_trigram(w, c, g, col, cnt_u)?;
            }
            if exact_done && !exp_bloom {
                continue;
            }
            let shared_ok = c >= 64 || shared.is_none_or(|s| s.skip_colmask & (1u64 << c) != 0);
            let auto_bloom = !exact_done
                && cnt >= SIFT_SKIP_FILTER_MIN_ROWS
                && ((c as i32) != lead || col.kind == SIFT_CELL_STR as i32)
                && shared_ok
                && skip_auto_room(w, stream_cap);
            let do_exp = exp_bloom
                && w.skip_explicit_bytes < SIFT_AUX_EXPLICIT_SKIP_CAP
                && w.skip_filter_bytes + w.skip_explicit_bytes < SIFT_AUX_SKIP_AGG_CAP;
            if do_exp || auto_bloom {
                let bpk = if exp_bloom { SIFT_SBBF_BPK } else { SIFT_SBBF_BPK_LEAN };
                let nd = skip_distinct_hashes(w, col, cnt_u, SKIP_TAB_N, &mut r_cur, &mut nd_cur) as u32;
                let nb = sbbf_nblocks(nd, bpk);
                let mut blocks = vec![0u8; (nb as usize) * SIFT_SBBF_BLOCK_BYTES];
                let cur_gen = w.skip_gen;
                let tgen = raw_slice(w.skip_tab_gen, SKIP_TAB_N);
                let tab = raw_slice(w.skip_tab, SKIP_TAB_N);
                for (&tg, &tv) in tgen.iter().zip(tab.iter()) {
                    if tg == cur_gen {
                        sift_sbbf_insert(blocks.as_mut_ptr().cast(), nb, tv);
                    }
                }
                let sidx = skip_stream_of(w, c, SIFT_SKIP_BLOOM_SB, bpk as u16)?;
                skip_put_unsaturated(w, sidx, g, &blocks, exp_bloom)?;
            }
        }
        Ok(())
    }
}
