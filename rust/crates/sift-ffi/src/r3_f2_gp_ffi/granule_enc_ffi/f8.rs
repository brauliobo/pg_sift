//! Submodule `f8` of `granule_enc_ffi`.

use super::*;

use sift_granule::enc::{F8Pick, choose_f8_picks};

struct F8Plan {
    primary: F8Pick,
    fallback: F8Pick,
    tz: u8,
    raw_cap: u64,
}

pub(super) fn wrap_alg(opt: &CChunkOpts) -> c_int {
    if opt.alg < 0 {
        return 0;
    }
    if !tier_is_cold(opt.tier) {
        // SAFETY: `sift_host_colz_available` never longjmps.
        return if unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) } {
            SIFT_CC_ALG_LZ4 as c_int
        } else {
            0
        };
    }
    if opt.alg > 0 {
        return opt.alg;
    }
    // SAFETY: `sift_host_colz_available` never longjmps.
    if unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) } {
        SIFT_CC_ALG_ZSTD as c_int
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    } else if unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) } {
        SIFT_CC_ALG_LZ4 as c_int
    } else {
        0
    }
}

fn f8_est_alprd(ubits: &[u64], sn: u32, nn: u32, tz: u8) -> u64 {
    let mut best = u64::MAX;
    for lb in (SIFT_ALP_RD_MIN_LEFT..=SIFT_ALP_RD_MAX_LEFT).rev() {
        let mut val = [0u16; SIFT_F8_SAMPLE];
        let mut cnt = [0u32; SIFT_F8_SAMPLE];
        let mut nv = 0usize;
        let mut hits = 0u32;
        let rb = 64 - lb - tz as i32;
        if rb < 1 {
            continue;
        }
        for &u in &ubits[..sn as usize] {
            let top = (u >> (64 - lb)) as u16;
            let mut d = 0;
            while d < nv && val[d] != top {
                d += 1;
            }
            if d == nv {
                val[nv] = top;
                cnt[nv] = 0;
                nv += 1;
            }
            cnt[d] += 1;
        }
        for k in 1..nv {
            let mut j = k;
            while j > 0 && cnt[j - 1] < cnt[j] {
                cnt.swap(j, j - 1);
                j -= 1;
            }
        }
        for &c in &cnt[..nv.min(SIFT_ALP_RD_DICT)] {
            hits += c;
        }
        let s_exc = sn - hits;
        if s_exc > sn / 16 {
            continue;
        }
        let cand = 8
            + 16
            + ((nn as u64) * 3).div_ceil(8)
            + ((nn as u64) * (rb as u64)).div_ceil(8)
            + ((nn as u64) * (s_exc as u64) / (sn as u64)) * 4;
        if cand < best {
            best = cand;
        }
    }
    best
}

fn f8_take_sample(vals: *const f64, nn: u32, samp: &mut [f64], win: usize) -> u32 {
    let cap = SIFT_F8_SAMPLE_WINS * win;
    if (nn as usize) <= cap {
        // SAFETY: `vals` has `nn` `f64`s.
        unsafe { ptr::copy_nonoverlapping(vals, samp.as_mut_ptr(), nn as usize) };
        return nn;
    }
    for w in 0..SIFT_F8_SAMPLE_WINS {
        let off =
            (((nn as u64 - win as u64) * (w as u64)) / (SIFT_F8_SAMPLE_WINS as u64 - 1)) as usize;
        // SAFETY: `off + win <= nn`.
        unsafe { ptr::copy_nonoverlapping(vals.add(off), samp.as_mut_ptr().add(w * win), win) };
    }
    cap as u32
}

fn f8_est_bss(vals: *const f64, nn: u32, alg: c_int) -> u64 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if alg <= 0 || !unsafe { sift_host_colz_available(alg as u8) } {
        return u64::MAX;
    }
    let mut samp = [0.0f64; SIFT_F8_BSS_SAMPLE];
    let mut bss = [0u8; SIFT_F8_BSS_SAMPLE * 8];
    let mut zout = [0u8; SIFT_F8_BSS_SAMPLE * 8 + 256];
    let sn = f8_take_sample(vals, nn, &mut samp, SIFT_F8_BSS_WIN);
    // SAFETY: buffers match `sn` values.
    unsafe { sift_f2d_gran_bss_encode_f8(samp.as_ptr(), sn, bss.as_mut_ptr()) };
    // SAFETY: `host_colz_compress` never longjmps.
    let zlen = unsafe {
        host_colz_compress(
            alg,
            0,
            bss.as_ptr().cast(),
            (sn as usize) * 8,
            zout.as_mut_ptr().cast(),
            zout.len(),
        )
    };
    if zlen > 0 {
        ((zlen - zlen.min(SIFT_F8_BSS_FRAME)) as u64) * (nn as u64) / (sn as u64)
            + SIFT_F8_BSS_FRAME as u64
    } else {
        u64::MAX
    }
}

fn f8_select_plan(vals: *const f64, nn: u32, opt: &CChunkOpts, is_f4: bool) -> F8Plan {
    let mut all_or: u64 = 0;
    for i in 0..nn as usize {
        // SAFETY: `vals` has `nn` `f64`s.
        all_or |= unsafe { *vals.add(i) }.to_bits();
    }
    let tz = if all_or == 0 {
        0
    } else {
        all_or.trailing_zeros().min(SIFT_ALPRD_MAX_TZ) as u8
    };
    let raw_cap = (nn as u64) * 8 * 95 / 100;
    let mut samp = [0.0f64; SIFT_F8_SAMPLE];
    let mut ubits = [0u64; SIFT_F8_SAMPLE];
    let sn = f8_take_sample(vals, nn, &mut samp, SIFT_F8_SAMPLE_WIN);
    for i in 0..sn as usize {
        ubits[i] = samp[i].to_bits();
    }
    let walg = if tier_is_cold(opt.tier) {
        wrap_alg(opt)
    } else {
        0
    };
    // SAFETY: `sift_f8_est_alp` never longjmps.
    let est_alp = unsafe { sift_f8_est_alp(samp.as_ptr(), sn, nn, is_f4) };
    let est_rd = f8_est_alprd(&ubits, sn, nn, tz);
    let est_bss = f8_est_bss(vals, nn, walg);
    let (primary, fallback) = choose_f8_picks(est_alp, est_rd, est_bss, raw_cap, walg != 0);
    F8Plan {
        primary,
        fallback,
        tz,
        raw_cap,
    }
}

fn put_rd_bits(dst: *mut u8, at: u64, v: u64, w: i32) {
    let shift = (at & 7) as i32;
    let x = v << shift;
    // SAFETY: caller sized `dst` with MAXALIGN padding.
    let p = unsafe { dst.add((at >> 3) as usize) };
    let mut j = 0;
    while j * 8 < w + shift {
        // SAFETY: `j < 8` and within `dst`.
        unsafe { *p.add(j as usize) |= (x >> (8 * j)) as u8 };
        j += 1;
    }
}

fn put_alp_rd(
    s: &mut CStringInfoData,
    vals: *const f64,
    nn: c_int,
    tz: i32,
    raw_cap: u64,
) -> Result<bool, SiftError> {
    // SAFETY: `vals` has `nn` `f64`s.
    let val_slice = unsafe { core::slice::from_raw_parts(vals, nn as usize) };
    let Some(sel) = sift_codec::float::alprd_select_best(val_slice, tz as u8) else {
        return Ok(false);
    };
    if sel.body_len >= raw_cap {
        return Ok(false);
    }
    let lb = i32::from(sel.lb);
    let rb = 64 - lb - tz;
    let clen = maxalign(((nn as usize) * 3).div_ceil(8));
    let rlen = maxalign(((nn as usize) * (rb as usize)).div_ceil(8));
    let mut codes = vec![0u8; clen];
    let mut rights = vec![0u8; rlen];
    let mut exc_pos = Vec::with_capacity((nn as usize) / 16 + 1);
    let mut exc_left = Vec::with_capacity((nn as usize) / 16 + 1);
    let dict = sel.dict;
    let n_dict = sel.n_dict;
    let rmask = if rb >= 64 { u64::MAX } else { (1u64 << rb) - 1 };
    for (i, &v) in val_slice.iter().enumerate() {
        let u = v.to_bits();
        let left = (u >> (64 - lb)) as u16;
        let mut d = 0;
        while d < n_dict && dict[d] != left {
            d += 1;
        }
        if d == n_dict {
            exc_pos.push(i as u16);
            exc_left.push(left);
            d = 0;
        }
        put_rd_bits(codes.as_mut_ptr(), (i as u64) * 3, d as u64, 3);
        put_rd_bits(
            rights.as_mut_ptr(),
            (i as u64) * (rb as u64),
            (u >> tz) & rmask,
            rb,
        );
    }
    let n_exc = exc_pos.len() as u32;
    let mut hdr = [0u8; 8];
    hdr[0] = lb as u8;
    hdr[1] = n_dict as u8;
    hdr[2] = tz as u8;
    hdr[3] = if n_exc > 0 { SIFT_ALPRD_HAS_EXC } else { 0 };
    hdr[4..8].copy_from_slice(&n_exc.to_ne_bytes());
    sb_append(s, &hdr)?;
    sb_append_raw(s, dict.as_ptr().cast::<u8>(), SIFT_ALP_RD_DICT * 2)?;
    sb_append(s, &codes)?;
    sb_append(s, &rights)?;
    if n_exc > 0 {
        sb_append_raw(s, exc_pos.as_ptr().cast::<u8>(), exc_pos.len() * 2)?;
        sb_append_raw(s, exc_left.as_ptr().cast::<u8>(), exc_left.len() * 2)?;
        sb_pad8(s)?;
    }
    Ok(true)
}

fn put_alp(
    s: &mut CStringInfoData,
    vals: *const f64,
    nn: c_int,
    opt: &CChunkOpts,
    raw_cap: u64,
    is_f4: bool,
) -> Result<bool, SiftError> {
    let keys = scope_alloc_t::<i64>(nn.max(1) as usize, false)?;
    for i in 0..nn as usize {
        // SAFETY: `vals` has `nn` `f64`s.
        unsafe { *keys.add(i) = col_f8_key(*vals.add(i)) };
    }
    // SAFETY: `sift_alp_npatch` never longjmps.
    let npatch = unsafe { sift_alp_npatch(vals, keys, nn) };
    let mut pol = SiftCcPolicy {
        mode: 0,
        alg: 0,
        level: 0,
        explicit_encs: 0,
        encs: 0,
        fast_decode: 0,
    };
    cc_policy_tier_impl(&mut pol, opt.tier, opt.alg);
    let mut blob = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let r = (|| {
        sb_init(&mut blob)?;
        let kind = if is_f4 { SIFT_CC_F4 } else { SIFT_CC_F8 };
        cc_encode_to_sb(&mut blob, kind, keys, nn as u32, &pol, None)?;
        let patch_len = if npatch == 0 {
            0
        } else {
            maxalign_u64((npatch as u64) * 4) + (npatch as u64) * 8
        };
        let ok = 8 + (blob.len as u64) + patch_len < raw_cap;
        if ok {
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_r3_alp_put_try` is arena-safe and never longjmps.
                unsafe { sift_r3_alp_put_try(s, &blob, vals, keys, nn, npatch, eb) }
            })?;
        }
        Ok(ok)
    })();
    sb_free(&mut blob);
    // SAFETY: `keys` was allocated by `scope_alloc_t`.
    unsafe { scope_free(keys.cast()) };
    r
}

#[repr(C)]
struct BssFrames {
    vals: *const f64,
    alg: c_int,
}

unsafe extern "C" fn put_bss_frame_cb(
    frame: *mut CStringInfoData,
    first: c_int,
    cnt: c_int,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to `BssFrames` on caller stack.
    let bf = unsafe { &*arg.cast::<BssFrames>() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_frame_f8_put` is a pure Rust FFI function.
    let _ =
        unsafe { sift_rs_frame_f8_put(frame, bf.vals.add(first as usize), cnt, bf.alg, &mut eb) };
}

fn put_f8_pick(
    s: &mut CStringInfoData,
    pick: F8Pick,
    vals: *const f64,
    nn: c_int,
    plan: &F8Plan,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
    is_f4: bool,
) -> Result<bool, SiftError> {
    match pick {
        F8Pick::Alp => {
            if !put_alp(s, vals, nn, opt, plan.raw_cap, is_f4)? {
                return Ok(false);
            }
            rf.enc |= SIFT_CENC_ALP;
            Ok(true)
        }
        F8Pick::AlpRd => {
            if !put_alp_rd(s, vals, nn, plan.tz as i32, plan.raw_cap)? {
                return Ok(false);
            }
            rf.enc |= SIFT_CENC_ALP_RD;
            Ok(true)
        }
        F8Pick::Bss => {
            if opt.framed {
                let mut bf = BssFrames {
                    vals,
                    alg: wrap_alg(opt),
                };
                crate::guard::host_try(|eb| {
                    // SAFETY: `sift_rs_frames_put` calls `put_bss_frame_cb`.
                    unsafe {
                        sift_rs_frames_put(
                            s,
                            nn,
                            put_bss_frame_cb,
                            (&mut bf as *mut BssFrames).cast(),
                            eb,
                        )
                    }
                })?;
                rf.enc |= SIFT_CENC_FLOAT_BSS | SIFT_ENC_FRAMED;
                return Ok(true);
            }
            let planes = scope_alloc((nn as usize) * 8, false)?.cast::<u8>();
            // SAFETY: `vals` has `nn` `f64`s and `planes` has `nn * 8` bytes.
            unsafe { sift_f2d_gran_bss_encode_f8(vals, nn as u32, planes) };
            let r = sb_append_raw(s, planes, (nn as usize) * 8);
            // SAFETY: `planes` was allocated by `scope_alloc`.
            unsafe { scope_free(planes.cast()) };
            r?;
            rf.enc |= SIFT_CENC_FLOAT_BSS;
            Ok(true)
        }
        F8Pick::Raw => {
            sb_append_raw(s, vals.cast::<u8>(), (nn as usize) * 8)?;
            rf.enc |= SIFT_CENC_FLOAT_RAW;
            Ok(true)
        }
    }
}

pub(super) fn put_f8(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    // SAFETY: `col.f` and `col.isnull` cover `n` rows.
    let vals = unsafe { super::pack_nonnull_col(col.f, col.isnull, n, nn)? };
    let is_f4 = col.hint == SIFT_CHINT_F4;
    let plan = if nn >= 8 {
        f8_select_plan(vals, nn as u32, opt, is_f4)
    } else {
        F8Plan {
            primary: F8Pick::Raw,
            fallback: F8Pick::Raw,
            tz: 0,
            raw_cap: 0,
        }
    };
    let r = (|| {
        if !put_f8_pick(s, plan.primary, vals, nn, &plan, rf, opt, is_f4)? {
            let _ = put_f8_pick(s, plan.fallback, vals, nn, &plan, rf, opt, is_f4)?;
        }
        Ok(())
    })();
    // SAFETY: `vals` was allocated by `scope_alloc_t`.
    unsafe { scope_free(vals.cast()) };
    r
}

pub(super) fn wrap_chunk(
    body: &mut CStringInfoData,
    alg: c_int,
    rf: &mut CChunkRef,
    probe: bool,
    deep: bool,
) -> Result<(), SiftError> {
    let min_len = if probe {
        SIFT_WRAP_HOT_MIN
    } else {
        SIFT_WRAP_MIN
    };
    if alg <= 0
        || body.len < min_len
        || (body.len as u32) > SIFT_CHUNK_RAW_MAX
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        || !unsafe { sift_host_colz_available(alg as u8) }
    {
        return Ok(());
    }
    // SAFETY: `sift_host_colz_bound` never longjmps.
    let cap = unsafe { sift_host_colz_bound(alg as u8, body.len as usize) };
    if cap == 0 || cap > MAX_ALLOC_SIZE {
        return Ok(());
    }
    let buf = scope_alloc(cap, false)?.cast::<u8>();
    let r: Result<(), SiftError> = (|| {
        if probe {
            // SAFETY: `body.len >= SIFT_WRAP_HOT_MIN >= 512`.
            let mut clen =
                unsafe { host_colz_compress(alg, 0, body.data.cast(), 512, buf.cast(), cap) };
            if clen == 0 || clen > 512 - 512 / 4 {
                // SAFETY: `body.len >= 512`.
                clen = unsafe {
                    host_colz_compress(
                        alg,
                        0,
                        body.data.add(body.len as usize - 512).cast(),
                        512,
                        buf.cast(),
                        cap,
                    )
                };
            }
            if clen == 0 || clen > 512 - 512 / 4 {
                return Ok(());
            }
        }
        // SAFETY: `body.data` has `body.len` bytes and `buf` has `cap` bytes.
        let clen = unsafe {
            host_colz_compress(alg, 0, body.data.cast(), body.len as usize, buf.cast(), cap)
        };
        let blen = body.len as usize;
        let thresh = blen - if deep { blen * 2 / 25 } else { blen / 8 };
        if clen != 0 && 8 + clen <= thresh {
            let hdr: [u32; 2] = [alg as u32, blen as u32];
            // SAFETY: `sift_host_stringinfo_reset` never longjmps.
            unsafe { sift_host_stringinfo_reset((body as *mut CStringInfoData).cast()) };
            sb_append_raw(body, hdr.as_ptr().cast::<u8>(), 8)?;
            sb_append_raw(body, buf, clen)?;
            rf.flags |= SIFT_CHUNK_COMPRESSED;
        }
        Ok(())
    })();
    // SAFETY: `buf` was allocated by `scope_alloc`.
    unsafe { scope_free(buf.cast()) };
    r
}

#[inline]
fn key_row_present(col: &CColIn, i: usize) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let isnull = !col.isnull.is_null() && unsafe { *col.isnull.add(i) };
    let tag = if !col.tag.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *col.tag.add(i) }
    } else {
        0
    };
    !isnull || (tag != SIFT_COLTAG_UNKNOWN && tag != SIFT_COLTAG_NONE)
}

pub(super) fn put_key_present(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
) -> Result<(), SiftError> {
    let mut npresent = 0i32;
    let mut eq_valid = true;
    let bitmap_bytes = ((n + 7) / 8) as u32;
    let present = scope_alloc(n.max(1) as usize, false)?.cast::<u8>();
    for i in 0..n as usize {
        let p = key_row_present(col, i);
        // SAFETY: `i < n`.
        unsafe { *present.add(i) = u8::from(p) };
        npresent += i32::from(p);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let valid = col.isnull.is_null() || !unsafe { *col.isnull.add(i) };
        eq_valid &= p == valid;
    }
    let r: Result<(), SiftError> = (|| {
        if npresent == 0 {
            rf.enc |= SIFT_ENC_KEY_ALL_ABSENT;
        } else if npresent == n {
            rf.enc |= SIFT_ENC_KEY_ALL_PRESENT;
        } else if eq_valid {
            rf.enc |= SIFT_ENC_KEY_EQ_VALID;
        } else {
            let list_bytes = 2 * npresent as u32;
            let neg_bytes = 2 * (n - npresent) as u32;
            rf.enc |= SIFT_ENC_KEY_HAS_MASK;
            let h = if list_bytes <= neg_bytes && list_bytes <= bitmap_bytes {
                CKeyPresentHdr {
                    mode: SIFT_KP_ARRAY16,
                    count: npresent as u16,
                    npresent: npresent as u32,
                }
            } else if neg_bytes <= bitmap_bytes {
                CKeyPresentHdr {
                    mode: SIFT_KP_NEG_ARRAY16,
                    count: (n - npresent) as u16,
                    npresent: npresent as u32,
                }
            } else {
                CKeyPresentHdr {
                    mode: SIFT_KP_BITMAP,
                    count: n as u16,
                    npresent: npresent as u32,
                }
            };
            sb_append_raw(
                s,
                (&h as *const CKeyPresentHdr).cast::<u8>(),
                core::mem::size_of::<CKeyPresentHdr>(),
            )?;
            if h.mode == SIFT_KP_BITMAP {
                put_flags_bitmap(s, present, n, false, false)?;
            } else {
                let want = h.mode == SIFT_KP_ARRAY16;
                for i in 0..n as usize {
                    // SAFETY: `i < n`.
                    if (unsafe { *present.add(i) } != 0) == want {
                        let idx = i as u16;
                        sb_append(s, &idx.to_ne_bytes())?;
                    }
                }
            }
            sb_pad8(s)?;
        }
        Ok(())
    })();
    // SAFETY: `present` was allocated by `scope_alloc`.
    unsafe { scope_free(present.cast()) };
    r
}

pub(super) fn wrappable(enc: u16) -> bool {
    if (enc & SIFT_ENC_FRAMED) != 0 {
        return false;
    }
    matches!(
        enc & SIFT_ENC_MASK,
        SIFT_CENC_STR_INLINE
            | SIFT_CENC_STR_VIEW
            | SIFT_CENC_FLOAT_BSS
            | SIFT_CENC_FLOAT_RAW
            | SIFT_CENC_UUID16
            | SIFT_CENC_NUM128
            | SIFT_CENC_INTERVAL16
            | SIFT_CENC_BOOL_BITS
    )
}

pub(crate) fn chunk_put_unwrapped_impl(
    out: &mut CStringInfoData,
    sp: *mut CChunkSplices,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    if n < 0 || n > SIFT_GRANULE_ROWS as c_int {
        return Err(invalid_err(format!(
            "sift: a chunk holds {n} values, past the {SIFT_GRANULE_ROWS} of a granule"
        )));
    }
    let nn = put_validity(out, col.isnull, n, rf)?;
    if has_tags(col, n) {
        put_exceptions(out, sp, col, n, rf, opt)?;
    }
    if col_in_key_leaf(col) || col.hint == SIFT_CHINT_KEY_PRESENT {
        put_key_present(out, col, n, rf)?;
    }
    if nn == 0 {
        rf.enc |= SIFT_CENC_ALL_NULL;
    } else if col.hint == SIFT_CHINT_KEY_PRESENT {
        rf.enc |= SIFT_CENC_KEY_PRESENT;
    } else if col.kind == SIFT_CELL_INT as i32 {
        chunk_put_int_impl(out, col, n, nn, rf, opt)?;
    } else if col.kind == SIFT_CELL_F8 as i32 {
        put_f8(out, col, n, nn, rf, opt)?;
    } else if chunk_str_wide_impl(col, n) {
        chunk_put_inline_impl(out, sp, col, n, rf)?;
    } else {
        let mut promoted = false;
        if !col_in_promo(col).is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_rs_chunk_put_promo` is a pure Rust FFI function.
                unsafe { sift_rs_chunk_put_promo(out, col, n, nn, rf, opt, &mut promoted, eb) }
            })?;
        }
        if !promoted {
            chunk_put_str_impl(out, col, n, nn, rf, opt)?;
        }
    }
    Ok(())
}

pub(crate) fn chunk_put_impl(
    body: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    let mut out = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    sb_init(&mut out)?;
    let r = (|| {
        chunk_put_unwrapped_impl(&mut out, ptr::null_mut(), col, n, rf, opt)?;
        if wrappable(rf.enc) && !(col.hint == SIFT_CHINT_UUID && tier_is_cold(opt.tier)) {
            wrap_chunk(
                &mut out,
                wrap_alg(opt),
                rf,
                !tier_is_cold(opt.tier),
                opt.tier == SIFT_TIER_COLD_L2,
            )?;
        }
        sb_append_raw(body, out.data.cast::<u8>(), out.len as usize)
    })();
    sb_free(&mut out);
    r
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_policy_tier(pol: *mut SiftCcPolicy, tier: c_int, alg: c_int) {
    // SAFETY: caller passes a valid `SiftCcPolicy`.
    cc_policy_tier_impl(unsafe { &mut *pol }, tier, alg);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_key_row_present(isnull: bool, tag: u8) -> bool {
    !isnull || (tag != SIFT_COLTAG_UNKNOWN && tag != SIFT_COLTAG_NONE)
}

// ---- Throwing entrypoints (invoked via thin C trampolines in r3_granule_pg.c) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_cc_blob_put(
    s: *mut CStringInfoData,
    blob: *const CStringInfoData,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid `StringInfo` pointers.
        let l = cc_blob_put_impl(unsafe { &mut *s }, unsafe { &*blob })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_len = l };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_put_cc_ints(
    s: *mut CStringInfoData,
    vals: *const i64,
    n: c_int,
    opt: *const CChunkOpts,
    out_enc: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let e = put_cc_ints_impl(unsafe { &mut *s }, vals, n, unsafe { &*opt })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_enc = e };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_put_int(
    s: *mut CStringInfoData,
    col: *const CColIn,
    n: c_int,
    nn: c_int,
    rf: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_put_int_impl(
            unsafe { &mut *s },
            unsafe { &*col },
            n,
            nn,
            unsafe { &mut *rf },
            unsafe { &*opt },
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_put_unwrapped(
    out: *mut CStringInfoData,
    sp: *mut CChunkSplices,
    col: *const CColIn,
    n: c_int,
    rf: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_put_unwrapped_impl(
            unsafe { &mut *out },
            sp,
            unsafe { &*col },
            n,
            unsafe { &mut *rf },
            unsafe { &*opt },
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_put(
    body: *mut CStringInfoData,
    col: *const CColIn,
    n: c_int,
    rf: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        chunk_put_impl(
            unsafe { &mut *body },
            unsafe { &*col },
            n,
            unsafe { &mut *rf },
            unsafe { &*opt },
        )
    })
}

// Keep `c_char` import clean.
#[allow(dead_code)]
fn _keep_char(_: *const c_char) {}
