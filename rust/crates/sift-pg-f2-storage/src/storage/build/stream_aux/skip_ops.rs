//! Split submodule of `mod`.

use sift_granule::granule_algo::{
    SkipIntCompact, analyze_skip_int_col, collect_str_trigrams, skip_gen_tab_insert,
};

use super::*;
use crate::f2::storage::common::{raw_slice, raw_slice_mut};

pub(super) fn skip_stream_ensure_gcap(s: &mut CSkipStreamCol, need: u32) -> Result<(), SiftError> {
    if s.gcap >= need {
        return Ok(());
    }
    let old_c = s.gcap as usize;
    let new_c = need as usize;
    let mut eb = SiftErrBuf::zeroed();
    s.plen = if !s.plen.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let p = unsafe { sift_host_realloc(s.plen.cast(), ptr::null_mut(), new_c * 4, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        p.cast()
    } else {
        scope_alloc(new_c * 4, true)?.cast()
    };
    s.flags = if !s.flags.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let p = unsafe { sift_host_realloc(s.flags.cast(), ptr::null_mut(), new_c, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        p.cast()
    } else {
        scope_alloc(new_c, false)?.cast()
    };
    if old_c > 0 {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::write_bytes(s.plen.add(old_c), 0, new_c - old_c) };
    }
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(s.flags.add(old_c), SIFT_SKIP_GRAN_NONE, new_c - old_c) };
    s.gcap = need;
    Ok(())
}

pub(super) fn skip_stream_of(
    w: &CStreamWriterPtr,
    col: usize,
    kind: u8,
    param: u16,
) -> Result<*mut CSkipStreamCol, SiftError> {
    let slot = col * (SIFT_SKIP_NKINDS + 1) + kind as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let sidx = unsafe { *w.skip_sidx().add(slot) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let gcap = unsafe { w.gcap() };
    if sidx >= 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { (*w.skip_streams()).add(sidx as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        skip_stream_ensure_gcap(unsafe { &mut *s }, gcap)?;
        return Ok(s);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n = unsafe { *w.nskip_streams() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cap = unsafe { *w.skip_cap() };
    if n == cap {
        let ncap = (cap * 2).max(16);
        let bytes = (ncap as usize) * core::mem::size_of::<CSkipStreamCol>();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let arr = if !unsafe { (*w.skip_streams()).is_null() } {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let p = unsafe {
                sift_host_realloc((*w.skip_streams()).cast(), ptr::null_mut(), bytes, &mut eb)
            };
            if p.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            p.cast()
        } else {
            scope_alloc(bytes, false)?.cast()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *w.skip_streams() = arr;
            *w.skip_cap() = ncap;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let s = unsafe { (*w.skip_streams()).add(n as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *s = CSkipStreamCol {
            col: col as u16,
            kind,
            is_explicit: false,
            param,
            _pad0: 0,
            data: core::mem::zeroed::<CPartBuf>(),
            plen: ptr::null_mut(),
            flags: ptr::null_mut(),
            gcap: 0,
            _pad1: 0,
        };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    skip_stream_ensure_gcap(unsafe { &mut *s }, gcap)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *w.skip_sidx().add(slot) = n;
        *w.nskip_streams() = n + 1;
    }
    Ok(s)
}

pub(super) fn skip_put(
    w: &CStreamWriterPtr,
    s: &mut CSkipStreamCol,
    g: u32,
    payload: *const u8,
    len: u32,
    charge_auto: bool,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let gcap = unsafe { w.gcap() }.max(1) as u64;
    let meta = if s.data.len == 0 {
        maxalign_u64((gcap + 1) * 4 + gcap) + core::mem::size_of::<CSkipColDesc>() as u64
    } else {
        0
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *s.flags.add(g as usize) = SIFT_SKIP_GRAN_PRESENT;
        *s.plen.add(g as usize) = len;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_r3_part_buf_append(&mut s.data, payload.cast(), len as u64, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if charge_auto {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *w.skip_filter_bytes() += (len as u64) + meta };
    }
    Ok(())
}

#[inline]
pub(super) fn skip_auto_room(w: CStreamWriterPtr, stream_cap: u64) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let fb = unsafe { *w.skip_filter_bytes() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let eb = unsafe { *w.skip_explicit_bytes() };
    fb < stream_cap && fb + eb < SIFT_AUX_SKIP_AGG_CAP
}

pub(super) fn skip_distinct_hashes(
    w: &CStreamWriterPtr,
    c: &CColIn,
    n: usize,
    cap: usize,
    r_cur: &mut usize,
    nd: &mut usize,
) -> usize {
    // SAFETY: reads/increments generation and slices `skip_tab` / `skip_tab_gen` of `SKIP_TAB_N`.
    let (cur_g, tab, tgen, isnull_opt) = unsafe {
        let g = if *r_cur == 0 {
            *w.skip_gen() = w.skip_gen().wrapping_add(1);
            *w.skip_gen()
        } else {
            *w.skip_gen()
        };
        (
            g,
            raw_slice_mut(w.skip_tab(), SKIP_TAB_N),
            raw_slice_mut(w.skip_tab_gen(), SKIP_TAB_N),
            if c.isnull.is_null() {
                None
            } else {
                Some(raw_slice(c.isnull, n))
            },
        )
    };
    while *r_cur < n && *nd <= cap {
        let r = *r_cur;
        *r_cur += 1;
        if isnull_opt.is_some_and(|nu| nu[r]) {
            continue;
        }
        // SAFETY: hashes column value at row `r` via host SBBF hash functions.
        let h = unsafe {
            if c.kind == SIFT_CELL_INT as i32 {
                sift_sbbf_hash_i64(*c.i.add(r)) | 1
            } else if !c.s.is_null() {
                sift_sbbf_hash_bytes((*c.s.add(r)).cast(), *c.slen.add(r)) | 1
            } else {
                let pd = &*c.pdict.cast::<CR3DictEnc>();
                let dc = *c.dcode.add(r) as usize;
                sift_sbbf_hash_bytes((*pd.p.add(dc)).cast(), *pd.len.add(dc)) | 1
            }
        };
        if skip_gen_tab_insert(tab, tgen, cur_g, h) {
            *nd += 1;
        }
    }
    *nd
}

pub(super) fn skip_put_exact(
    w: &CStreamWriterPtr,
    s: &mut CSkipStreamCol,
    g: u32,
    vals: &[u64],
) -> Result<(), SiftError> {
    let mut buf = [0u8; 8 + SIFT_SKIP_EXACT_MAX * 8];
    let n = vals.len() as u32;
    buf[0..4].copy_from_slice(&n.to_ne_bytes());
    for (i, &v) in vals.iter().enumerate() {
        buf[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_ne_bytes());
    }
    skip_put(w, s, g, buf.as_ptr(), 8 + n * 8, true)
}

pub(super) fn skip_put_unsaturated(
    w: &CStreamWriterPtr,
    s: &mut CSkipStreamCol,
    g: u32,
    blocks: &[u8],
    is_explicit: bool,
) -> Result<(), SiftError> {
    let len = blocks.len() as u64;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let gcap = unsafe { w.gcap() }.max(1) as u64;
    let meta = if s.data.len == 0 {
        maxalign_u64((gcap + 1) * 4 + gcap) + core::mem::size_of::<CSkipColDesc>() as u64
    } else {
        0
    };
    let mut set = 0u64;
    for chunk in blocks.chunks_exact(8) {
        let word = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        set += word.count_ones() as u64;
    }
    if set * 100 < len * 8 * SIFT_SKIP_SATURATED_PCT {
        skip_put(w, s, g, blocks.as_ptr(), len as u32, !is_explicit)?;
        if is_explicit {
            s.is_explicit = true;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *w.skip_explicit_bytes() += len + meta };
        }
    }
    Ok(())
}

pub(super) fn skip_add_trigram(
    w: &CStreamWriterPtr,
    c: usize,
    g: u32,
    col: &CColIn,
    cnt: usize,
) -> Result<(), SiftError> {
    let tab_n = 32768usize;
    // SAFETY: reads scratch trigram tables and checks explicit skip cap.
    let (tri_tab, tris, isnull_opt) = unsafe {
        let tt = w.skip_tri_tab();
        if tt.is_null() || *w.skip_explicit_bytes() >= SIFT_AUX_EXPLICIT_SKIP_CAP {
            return Ok(());
        }
        (
            raw_slice_mut(tt, tab_n),
            raw_slice_mut(w.skip_tris(), SIFT_TRIGRAM_SATURATE),
            if col.isnull.is_null() {
                None
            } else {
                Some(raw_slice(col.isnull, cnt))
            },
        )
    };
    tri_tab.fill(0);
    let mut nt = 0usize;
    for r in 0..cnt {
        if isnull_opt.is_some_and(|nu| nu[r]) {
            continue;
        }
        // SAFETY: extracts byte slice for row `r` from inline string or dictionary.
        let bytes = unsafe {
            if !col.s.is_null() {
                raw_slice((*col.s.add(r)).cast::<u8>(), *col.slen.add(r) as usize)
            } else {
                let pd = &*col.pdict.cast::<CR3DictEnc>();
                let dc = *col.dcode.add(r) as usize;
                raw_slice((*pd.p.add(dc)).cast::<u8>(), *pd.len.add(dc) as usize)
            }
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
        // SAFETY: `blocks` holds `nb` SBBF blocks.
        unsafe { sift_sbbf_insert(blocks.as_mut_ptr().cast(), nb, h) };
    }
    let s = skip_stream_of(w, c, SIFT_SKIP_TRIGRAM_SB, SIFT_SBBF_BPK as u16)?;
    // SAFETY: `s` is a valid `CSkipStreamCol`.
    skip_put_unsaturated(w, unsafe { &mut *s }, g, &blocks, true)
}

pub(super) fn stream_skip_add_impl(
    w: &CStreamWriterPtr,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { w.want_skip() } {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let f = unsafe { w.f() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let shared = unsafe { w.shared() };
    let lead = if f.spec.nsort > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        (unsafe { *f.spec.sort_cols }) as c_int
    } else {
        -1
    };
    let stream_cap = 65536u64
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        .max((unsafe { w.gdata_bytes() } + (1u64 << 20)) * SIFT_AUX_SKIP_COMP_PERMILLE / 1000);
    for c in 0..f.ncols as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { &*gcols.add(c) };
        let dict = if !shared.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *(*shared).dicts.add(c) }
        } else {
            ptr::null_mut()
        };
        let decl = if !f.spec.skip_decl.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *f.spec.skip_decl.add(c) }
        } else {
            0
        };
        let exp_bloom = (decl & SIFT_SKIP_DECL_BLOOM) != 0;
        let exp_trigram = (decl & SIFT_SKIP_DECL_TRIGRAM) != 0;
        let eligible = col.group1 == 0
            && col.eoff.is_null()
            && ((col.kind == SIFT_CELL_INT as i32
                && matches!(
                    col.hint,
                    SIFT_CHINT_AUTO | SIFT_CHINT_NUM64 | SIFT_CHINT_BOOL
                ))
                || (col.kind == SIFT_CELL_STR as i32
                    && matches!(
                        col.hint,
                        SIFT_CHINT_AUTO | SIFT_CHINT_VIEW | SIFT_CHINT_UUID
                    )));
        if !eligible {
            continue;
        }
        let mut nn = 0usize;
        for r in 0..cnt as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if col.isnull.is_null() || !unsafe { *col.isnull.add(r) } {
                nn += 1;
            }
        }
        if nn == 0 {
            continue;
        }
        let mut exact_done = false;
        let mut r_cur = 0usize;
        let mut nd_cur = 0usize;
        if col.kind == SIFT_CELL_INT as i32 {
            // SAFETY: `col.i` and optional `col.isnull` hold `cnt` entries.
            let (ivals, nu_opt) = unsafe {
                (
                    raw_slice(col.i, cnt as usize),
                    if col.isnull.is_null() {
                        None
                    } else {
                        Some(raw_slice(col.isnull, cnt as usize))
                    },
                )
            };
            match analyze_skip_int_col(ivals, nu_opt, SIFT_SKIP_SPAN, SIFT_SKIP_EXACT_MAX) {
                SkipIntCompact::Bitset64 { base, bits } => {
                    if skip_auto_room(*w, SIFT_AUX_SKIP_AGG_CAP) {
                        let bs = CSkipIntBitset64 { base, bits };
                        let s = skip_stream_of(w, c, SIFT_SKIP_INT_BITSET64, 0)?;
                        skip_put(
                            w,
                            // SAFETY: `s` is a valid `CSkipStreamCol`.
                            unsafe { &mut *s },
                            g,
                            (&bs as *const CSkipIntBitset64).cast::<u8>(),
                            16,
                            true,
                        )?;
                    }
                    exact_done = true;
                }
                SkipIntCompact::ExactSet(uvals) => {
                    if skip_auto_room(*w, SIFT_AUX_SKIP_AGG_CAP) {
                        let s = skip_stream_of(w, c, SIFT_SKIP_EXACT_SET, 0)?;
                        // SAFETY: `s` is a valid `CSkipStreamCol`.
                        skip_put_exact(w, unsafe { &mut *s }, g, &uvals)?;
                    }
                    exact_done = true;
                }
                SkipIntCompact::Empty | SkipIntCompact::TooMany => {}
            }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        } else if !dict.is_null() && unsafe { (*dict).n } <= SIFT_SKIP_DICT_MAX {
            if skip_auto_room(*w, SIFT_AUX_SKIP_AGG_CAP) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let dn = unsafe { (*dict).n };
                let nwords = dn.div_ceil(64) as usize;
                let mut bits = [0u64; (SIFT_SKIP_DICT_MAX / 64) as usize];
                for r in 0..cnt as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if !col.isnull.is_null() && unsafe { *col.isnull.add(r) } {
                        continue;
                    }
                    let code = if !col.dcode.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { *col.dcode.add(r) }
                    } else {
                        shared_dict_code_impl(
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { &*shared },
                            c,
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *col.s.add(r) },
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *col.slen.add(r) },
                        )?
                    };
                    if code >= dn {
                        return Err(invalid_err(
                            "sift: dictionary code out of range in stream skip",
                        ));
                    }
                    bits[(code >> 6) as usize] |= 1u64 << (code & 63);
                }
                let s = skip_stream_of(w, c, SIFT_SKIP_DICT_BITSET, nwords as u16)?;
                skip_put(
                    w,
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { &mut *s },
                    g,
                    bits.as_ptr().cast::<u8>(),
                    (nwords * 8) as u32,
                    true,
                )?;
            }
            exact_done = true;
        } else {
            let nd = skip_distinct_hashes(
                w,
                col,
                cnt as usize,
                SIFT_SKIP_EXACT_MAX,
                &mut r_cur,
                &mut nd_cur,
            );
            if nd <= SIFT_SKIP_EXACT_MAX {
                if skip_auto_room(*w, SIFT_AUX_SKIP_AGG_CAP) {
                    let mut h = Vec::with_capacity(nd);
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let cur_gen = unsafe { *w.skip_gen() };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let tgen = unsafe { w.skip_tab_gen() };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let tab = unsafe { w.skip_tab() };
                    for i in 0..SKIP_TAB_N {
                        if h.len() >= SIFT_SKIP_EXACT_MAX {
                            break;
                        }
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        if unsafe { *tgen.add(i) } == cur_gen {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            h.push(unsafe { *tab.add(i) });
                        }
                    }
                    h.sort_unstable();
                    let s = skip_stream_of(w, c, SIFT_SKIP_EXACT_SET, SIFT_SKIP_EXACT_HASHES)?;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    skip_put_exact(w, unsafe { &mut *s }, g, &h)?;
                }
                exact_done = true;
            }
        }
        if exp_trigram && col.kind == SIFT_CELL_STR as i32 {
            skip_add_trigram(w, c, g, col, cnt as usize)?;
        }
        if exact_done && !exp_bloom {
            continue;
        }
        let shared_ok =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            c >= 64 || shared.is_null() || (unsafe { (*shared).skip_colmask } & (1u64 << c)) != 0;
        let auto_bloom = !exact_done
            && cnt >= SIFT_SKIP_FILTER_MIN_ROWS
            && ((c as c_int) != lead || col.kind == SIFT_CELL_STR as i32)
            && shared_ok
            && skip_auto_room(*w, stream_cap);
        let do_exp = exp_bloom
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            && unsafe { *w.skip_explicit_bytes() } < SIFT_AUX_EXPLICIT_SKIP_CAP
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            && unsafe { *w.skip_filter_bytes() + *w.skip_explicit_bytes() } < SIFT_AUX_SKIP_AGG_CAP;
        if do_exp || auto_bloom {
            let bpk = if exp_bloom {
                SIFT_SBBF_BPK
            } else {
                SIFT_SBBF_BPK_LEAN
            };
            let nd = skip_distinct_hashes(w, col, cnt as usize, SKIP_TAB_N, &mut r_cur, &mut nd_cur)
                as u32;
            let nb = sbbf_nblocks(nd, bpk);
            let mut blocks = vec![0u8; (nb as usize) * SIFT_SBBF_BLOCK_BYTES];
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cur_gen = unsafe { *w.skip_gen() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tgen = unsafe { w.skip_tab_gen() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tab = unsafe { w.skip_tab() };
            for i in 0..SKIP_TAB_N {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { *tgen.add(i) } == cur_gen {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_sbbf_insert(blocks.as_mut_ptr().cast(), nb, *tab.add(i)) };
                }
            }
            let s = skip_stream_of(w, c, SIFT_SKIP_BLOOM_SB, bpk as u16)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            skip_put_unsaturated(w, unsafe { &mut *s }, g, &blocks, exp_bloom)?;
        }
    }
    Ok(())
}
