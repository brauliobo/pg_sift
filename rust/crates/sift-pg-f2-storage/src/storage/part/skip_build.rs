//! Live C-ABI cutover for `src/col/skip/build.c`, backed by `sift_granule::skip`
//! and `sift_simd::sbbf`.

use core::ffi::{c_char, c_int, c_void};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::skip::{
    SKIP_DECL_BLOOM, SKIP_DECL_TRIGRAM, SKIP_DESC_EXPLICIT, SKIP_DICT_MAX, SKIP_EXACT_HASHES,
    SKIP_EXACT_MAX, SKIP_FILTER_MIN_ROWS, SKIP_GRAN_EMPTY, SKIP_GRAN_NONE, SKIP_GRAN_PRESENT,
    SKIP_MAGIC, SKIP_NKINDS, SKIP_SATURATED_PCT, SKIP_SPAN, SKIP_TRIGRAM_MAX_BLOCKS,
    SKIP_TRIGRAM_SATURATE, SKIP_VERSION, SkipColDesc, SkipIndexHeader, SkipIntBitset64, SkipKind,
    skip_hash_bytes, skip_hash_i64, skip_hash_trigram, skip_trigram,
};
use sift_sketches::sbbf::nblocks as sbbf_nblocks;
use sift_sketches::{SBBF_BPK, SBBF_BPK_LEAN, Sbbf};

use crate::f2::storage::abi::base::{
    CColIn, CColPromo, CDictEnc, CPartBuf, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO,
    SIFT_CHINT_BOOL, SIFT_CHINT_NUM64, SIFT_CHINT_UUID, SIFT_CHINT_VIEW, sift_f2d_aux_bloom_ok,
    sift_f2d_aux_skip_budget, sift_f2d_aux_skip_caps, sift_f2d_aux_trigram_ok, sift_f2d_dict_code,
    sift_f2d_limit_skip_off_max, sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::structs::CSiftRows;
use crate::f2::storage::common::err_from_buf;

const TAB_N: usize = 16384;
const TRI_TAB_N: usize = 32768;
const TRI_CANCEL_BYTES: usize = 65536;

use crate::f2::storage::abi::granule::maxalign64;

pub(crate) unsafe fn needs_dict_bitset(decl: *const u8, col: usize, nd: u32) -> bool {
    nd as usize <= SKIP_DICT_MAX
        && !decl.is_null()
        && unsafe { *decl.add(col) & SKIP_DECL_BLOOM != 0 }
}

struct Stream {
    col: u16,
    kind: u8,
    is_explicit: bool,
    param: u16,
    data: Vec<u8>,
    plen: Vec<u32>,
    flags: Vec<u8>,
}

impl Stream {
    fn new(ng: usize, col: u16, kind: u8, param: u16) -> Self {
        Self {
            col,
            kind,
            is_explicit: false,
            param,
            data: Vec::new(),
            plen: vec![0u32; ng],
            flags: vec![SKIP_GRAN_NONE; ng],
        }
    }

    fn put(&mut self, g: usize, payload: &[u8]) {
        self.flags[g] = SKIP_GRAN_PRESENT;
        self.plen[g] = payload.len() as u32;
        self.data.extend_from_slice(payload);
    }
}

struct Builder {
    ng: usize,
    streams: Vec<Stream>,
    bytes: u64,
    explicit_bytes: u64,
    tab: Vec<u64>,
    tris: Vec<u32>,
    tri_tab: Vec<u32>,
    sidx: Vec<i32>,
}

impl Builder {
    fn stream_of(&mut self, col: usize, kind: SkipKind, param: u16) -> usize {
        let slot = col * (SKIP_NKINDS + 1) + (kind as usize);
        if self.sidx[slot] < 0 {
            let idx = self.streams.len();
            self.streams
                .push(Stream::new(self.ng, col as u16, kind as u8, param));
            self.sidx[slot] = idx as i32;
        }
        self.sidx[slot] as usize
    }
}

struct Candidate {
    col: usize,
    kind: SkipKind,
    want: Vec<bool>,
    weight: u32,
    is_explicit: bool,
}

#[inline]
fn col_eligible(c: &CColIn) -> bool {
    if c.group1 > 0 || !c.eoff.is_null() {
        return false;
    }
    if c.kind == (SIFT_CELL_INT as i32) {
        matches!(c.hint, SIFT_CHINT_AUTO | SIFT_CHINT_NUM64 | SIFT_CHINT_BOOL)
    } else {
        c.kind == (SIFT_CELL_STR as i32)
            && matches!(c.hint, SIFT_CHINT_AUTO | SIFT_CHINT_VIEW | SIFT_CHINT_UUID)
    }
}

#[inline]
fn is_null(c: &CColIn, r: usize) -> bool {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    !c.isnull.is_null() && unsafe { *c.isnull.add(r) }
}

#[inline]
fn str_at(c: &CColIn, r: usize) -> &[u8] {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !c.s.is_null() {
            let p = *c.s.add(r);
            let len = (*c.slen.add(r)) as usize;
            if len == 0 || p.is_null() {
                &[]
            } else {
                slice::from_raw_parts(p.cast::<u8>(), len)
            }
        } else {
            let code = (*c.dcode.add(r)) as usize;
            let pd = &*c.pdict;
            let p = *pd.p.add(code);
            let len = (*pd.len.add(code)) as usize;
            if len == 0 || p.is_null() {
                &[]
            } else {
                slice::from_raw_parts(p.cast::<u8>(), len)
            }
        }
    }
}

#[inline]
unsafe fn row_hash(c: &CColIn, r: usize) -> u64 {
    if c.kind == (SIFT_CELL_INT as i32) {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        skip_hash_i64(unsafe { *c.i.add(r) })
    } else {
        skip_hash_bytes(str_at(c, r))
    }
}

fn colin_slice(c: &CColIn, from: usize) -> CColIn {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut s = *c;
        if !s.i.is_null() {
            s.i = s.i.add(from);
        }
        if !s.f.is_null() {
            s.f = s.f.add(from);
        }
        if !s.s.is_null() {
            s.s = s.s.add(from);
        }
        if !s.slen.is_null() {
            s.slen = s.slen.add(from);
        }
        if !s.isnull.is_null() {
            s.isnull = s.isnull.add(from);
        }
        if !s.tag.is_null() {
            s.tag = s.tag.add(from);
        }
        if !s.dcode.is_null() {
            s.dcode = s.dcode.add(from);
        }
        s
    }
}

fn distinct_hashes(b: &mut Builder, c: &CColIn, n: usize, cap: usize) -> usize {
    b.tab.fill(0);
    let mut nd = 0usize;
    for r in 0..n {
        if is_null(c, r) {
            continue;
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let h = unsafe { row_hash(c, r) };
        let mut at = ((h >> 40) as usize) & (TAB_N - 1);
        while b.tab[at] != 0 && b.tab[at] != h {
            at = (at + 1) & (TAB_N - 1);
        }
        if b.tab[at] == 0 {
            b.tab[at] = h;
            nd += 1;
            if nd > cap {
                return nd;
            }
        }
    }
    nd
}

fn table_sorted(b: &Builder, out: &mut [u64]) -> usize {
    let mut m = 0usize;
    for &v in &b.tab {
        if v != 0 {
            out[m] = v;
            m += 1;
        }
    }
    out[..m].sort_unstable();
    m
}

fn int_granule(b: &mut Builder, col: usize, g: usize, c: &CColIn, n: usize) -> (bool, bool) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut min = i64::MAX;
        let mut max = i64::MIN;
        let mut nn = 0usize;
        for r in 0..n {
            if !is_null(c, r) {
                let v = *c.i.add(r);
                min = min.min(v);
                max = max.max(v);
                nn += 1;
            }
        }
        if nn == 0 {
            return (false, true);
        }
        if (max as u64).wrapping_sub(min as u64) < SKIP_SPAN {
            let mut bs = SkipIntBitset64 { base: min, bits: 0 };
            for r in 0..n {
                if !is_null(c, r) {
                    let v = *c.i.add(r);
                    bs.bits |= 1u64 << ((v as u64).wrapping_sub(min as u64));
                }
            }
            let mut pay = [0u8; 16];
            pay[0..8].copy_from_slice(&bs.base.to_le_bytes());
            pay[8..16].copy_from_slice(&bs.bits.to_le_bytes());
            let si = b.stream_of(col, SkipKind::IntBitset64, 0);
            b.streams[si].put(g, &pay);
            return (false, false);
        }
        let mut vals = [0i64; SKIP_EXACT_MAX + 1];
        let mut nd = 0usize;
        let mut few = true;
        for r in 0..n {
            if !few {
                break;
            }
            if is_null(c, r) {
                continue;
            }
            let v = *c.i.add(r);
            if !vals[..nd].contains(&v) {
                few = nd < SKIP_EXACT_MAX;
                if few {
                    vals[nd] = v;
                    nd += 1;
                }
            }
        }
        if few {
            vals[..nd].sort_unstable();
            let mut pay = Vec::with_capacity(8 + nd * 8);
            pay.extend_from_slice(&(nd as u32).to_le_bytes());
            pay.extend_from_slice(&[0u8; 4]);
            for &v in &vals[..nd] {
                pay.extend_from_slice(&v.to_le_bytes());
            }
            let si = b.stream_of(col, SkipKind::ExactSet, 0);
            b.streams[si].put(g, &pay);
        }
        (!few, false)
    }
}

unsafe fn str_granule(
    b: &mut Builder,
    col: usize,
    g: usize,
    c: &CColIn,
    n: usize,
    dict: *const CDictEnc,
) -> (bool, bool) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nn = 0usize;
        for r in 0..n {
            if !is_null(c, r) {
                nn += 1;
            }
        }
        if nn == 0 {
            return (false, true);
        }
        if !dict.is_null() {
            let dn = (*dict).n as usize;
            if dn <= SKIP_DICT_MAX && b.ng > 1 {
                let nwords = dn.div_ceil(64);
                let mut bits = [0u64; SKIP_DICT_MAX / 64];
                for r in 0..n {
                    if is_null(c, r) {
                        continue;
                    }
                    let code = if !c.dcode.is_null() {
                        *c.dcode.add(r) as usize
                    } else {
                        let s = str_at(c, r);

                        sift_f2d_dict_code(dict, s.as_ptr().cast::<c_char>(), s.len() as u32)
                            as usize
                    };
                    bits[code >> 6] |= 1u64 << (code & 63);
                }
                let mut pay = Vec::with_capacity(nwords * 8);
                for &w in &bits[..nwords] {
                    pay.extend_from_slice(&w.to_le_bytes());
                }
                let si = b.stream_of(col, SkipKind::DictBitset, nwords as u16);
                b.streams[si].put(g, &pay);
                return (false, false);
            }
        }
        let nd = distinct_hashes(b, c, n, SKIP_EXACT_MAX);
        if nd > SKIP_EXACT_MAX {
            return (true, false);
        }
        let mut h = [0u64; SKIP_EXACT_MAX];
        let m = table_sorted(b, &mut h);
        let mut pay = Vec::with_capacity(8 + m * 8);
        pay.extend_from_slice(&(m as u32).to_le_bytes());
        pay.extend_from_slice(&[0u8; 4]);
        for &hv in &h[..m] {
            pay.extend_from_slice(&hv.to_le_bytes());
        }
        let si = b.stream_of(col, SkipKind::ExactSet, SKIP_EXACT_HASHES);
        b.streams[si].put(g, &pay);
        (false, false)
    }
}

fn put_unsaturated(s: &mut Stream, g: usize, blocks: &[u8]) {
    let mut set = 0u64;
    for chunk in blocks.chunks_exact(8) {
        let w = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        set += u64::from(w.count_ones());
    }
    if set * 100 < (blocks.len() as u64) * 8 * SKIP_SATURATED_PCT {
        s.put(g, blocks);
    }
}

fn bloom_granule(
    b: &mut Builder,
    s: &mut Stream,
    g: usize,
    c: &CColIn,
    n: usize,
    bpk: u32,
    is_explicit: bool,
) {
    if !is_explicit && n < SKIP_FILTER_MIN_ROWS {
        return;
    }
    let nd = distinct_hashes(b, c, n, TAB_N);
    if nd == 0 {
        return;
    }
    let nb = sbbf_nblocks(nd as u32, bpk);
    if let Ok(mut sbbf) = Sbbf::new(nb) {
        for &h in &b.tab {
            if h != 0 {
                sbbf.insert_hash(h);
            }
        }
        put_unsaturated(s, g, &sbbf.encode());
    }
}

fn distinct_trigrams(
    b: &mut Builder,
    c: &CColIn,
    n: usize,
) -> Result<Option<usize>, sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        b.tri_tab.fill(0);
        let (mut nt, mut bytes_since_check) = (0usize, 0usize);
        let mut seen_codes = if c.s.is_null() && !c.dcode.is_null() && !c.pdict.is_null() {
            vec![0u64; ((*c.pdict).n as usize).div_ceil(64)]
        } else {
            Vec::new()
        };
        for r in 0..n {
            if is_null(c, r) {
                continue;
            }
            if !seen_codes.is_empty() {
                let code = (*c.dcode.add(r)) as usize;
                let (w, bit) = (code >> 6, 1u64 << (code & 63));
                if let Some(slot) = seen_codes.get_mut(w) {
                    if (*slot & bit) != 0 {
                        continue;
                    }
                    *slot |= bit;
                }
            }
            let s = str_at(c, r);
            if s.len() < 3 {
                continue;
            }
            for i in 0..=(s.len() - 3) {
                bytes_since_check += 1;
                if bytes_since_check >= TRI_CANCEL_BYTES {
                    bytes_since_check = 0;
                    sift_pg_base::pg::check_interrupts()?;
                }
                let t = skip_trigram([s[i], s[i + 1], s[i + 2]]) + 1;
                let mut at = (t.wrapping_mul(0x9E37_79B1) >> 17) as usize;
                while b.tri_tab[at] != 0 && b.tri_tab[at] != t {
                    at = (at + 1) & (TRI_TAB_N - 1);
                }
                if b.tri_tab[at] == 0 {
                    if nt == SKIP_TRIGRAM_SATURATE {
                        return Ok(None);
                    }
                    b.tri_tab[at] = t;
                    b.tris[nt] = t - 1;
                    nt += 1;
                }
            }
        }
        Ok(Some(nt))
    }
}

fn trigram_granule(
    b: &mut Builder,
    s: &mut Stream,
    g: usize,
    c: &CColIn,
    n: usize,
    bpk: u32,
    is_explicit: bool,
) -> Result<(), sift_host::SiftError> {
    if !is_explicit && n < SKIP_FILTER_MIN_ROWS {
        return Ok(());
    }
    let Some(nt) = distinct_trigrams(b, c, n)? else {
        return Ok(());
    };
    if nt == 0 {
        return Ok(());
    }
    let nb = sbbf_nblocks(nt as u32, bpk).min(SKIP_TRIGRAM_MAX_BLOCKS);
    if let Ok(mut sbbf) = Sbbf::new(nb) {
        for &tri in &b.tris[..nt] {
            sbbf.insert_hash(skip_hash_trigram(tri));
        }
        put_unsaturated(s, g, &sbbf.encode());
    }
    Ok(())
}

fn filter_build(
    b: &mut Builder,
    cols: &[CColIn],
    gstart: &[c_int],
    cd: &Candidate,
    bpk: u32,
) -> Result<Stream, sift_host::SiftError> {
    {
        let mut s = Stream::new(b.ng, cd.col as u16, cd.kind as u8, bpk as u16);
        s.is_explicit = cd.is_explicit;
        for g in 0..b.ng {
            if !cd.want[g] {
                continue;
            }
            let from = gstart[g] as usize;
            let n = (gstart[g + 1] - gstart[g]) as usize;
            let sl = colin_slice(&cols[cd.col], from);
            if cd.kind == SkipKind::BloomSb {
                bloom_granule(b, &mut s, g, &sl, n, bpk, cd.is_explicit);
            } else {
                trigram_granule(b, &mut s, g, &sl, n, bpk, cd.is_explicit)?;
            }
        }
        Ok(s)
    }
}

fn filter_stream(
    b: &mut Builder,
    cols: &[CColIn],
    gstart: &[c_int],
    cd: &Candidate,
    budget: u64,
) -> Result<(), sift_host::SiftError> {
    let overhead = (core::mem::size_of::<SkipColDesc>() as u64)
        + maxalign64(((b.ng as u64) + 1) * 4 + (b.ng as u64));
    let payload_budget = budget.saturating_sub(overhead);
    if payload_budget == 0 {
        return Ok(());
    }
    let mut s = filter_build(b, cols, gstart, cd, SBBF_BPK)?;
    if (s.data.len() as u64) > payload_budget {
        s = filter_build(b, cols, gstart, cd, SBBF_BPK_LEAN)?;
    }
    if (s.data.len() as u64) <= payload_budget && !s.data.is_empty() {
        if cd.is_explicit {
            b.explicit_bytes += overhead + (s.data.len() as u64);
        } else {
            b.bytes += overhead + (s.data.len() as u64);
        }
        b.streams.push(s);
    }
    Ok(())
}

fn avg_len(col: &CColIn, nrows: usize) -> u64 {
    if col.slen.is_null() {
        return 0;
    }
    let mut bytes = 0u64;
    let mut cnt = 0u64;
    for i in 0..nrows.min(4096) {
        if cnt >= 1024 {
            break;
        }
        if !is_null(col, i) {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            bytes += u64::from(unsafe { *col.slen.add(i) });
            cnt += 1;
        }
    }
    bytes.checked_div(cnt).unwrap_or(0)
}

fn granule_all_null(c: &CColIn, n: usize) -> bool {
    if c.isnull.is_null() {
        return n == 0;
    }
    for r in 0..n {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !unsafe { *c.isnull.add(r) } {
            return false;
        }
    }
    true
}

/// # Safety
/// `pp` points to a non-null C string pointer; advances `*pp` past the item.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_decl_take(pp: *mut *const c_char) -> u8 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if pp.is_null() {
            return 0;
        }
        let mut p = (*pp).cast::<u8>();
        if p.is_null() {
            return 0;
        }
        let mut flag = 0u8;
        while (*p).is_ascii_whitespace() {
            p = p.add(1);
        }
        if *p == b':' {
            p = p.add(1);
            while (*p).is_ascii_whitespace() {
                p = p.add(1);
            }
            let match_kw = |ptr: *const u8, kw: &[u8]| -> bool {
                for (i, &ch) in kw.iter().enumerate() {
                    if *ptr.add(i) != ch {
                        return false;
                    }
                }
                let next = *ptr.add(kw.len());
                next == 0 || next == b',' || next.is_ascii_whitespace()
            };
            if match_kw(p, b"bloom") {
                flag = SKIP_DECL_BLOOM;
            } else if match_kw(p, b"trigram") {
                flag = SKIP_DECL_TRIGRAM;
            }
        }
        while *p != 0 && *p != b',' {
            p = p.add(1);
        }
        *pp = p.cast::<c_char>();
        flag
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_skip_build`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_skip_build(
    rows: *const c_void,
    gstart: *const c_int,
    ng_in: c_int,
    dicts: *const *const CDictEnc,
    promos: *const CColPromo,
    aux: *const c_void,
    out: *mut CPartBuf,
    built_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *built_out = false;
        if rows.is_null() || gstart.is_null() || ng_in <= 0 {
            return Ok(());
        }
        let r = &*rows.cast::<CSiftRows>();
        let nrows = r.nrows as usize;
        let ncols = r.ncols as usize;
        let cols_ptr = r.cols.cast::<CColIn>();
        let sort_cols = r.sort_cols;
        let nsort = r.nsort;
        let skip_decl = r.skip_decl;

        let ng = ng_in as usize;
        let budget = sift_f2d_aux_skip_budget(aux);
        let off_max = sift_f2d_limit_skip_off_max();
        let mut auto_cap = 0u64;
        let mut exp_cap = 0u64;
        sift_f2d_aux_skip_caps(budget, off_max, &mut auto_cap, &mut exp_cap);

        let mut has_explicit = false;
        if !skip_decl.is_null() {
            for c in 0..ncols {
                if *skip_decl.add(c) != 0 {
                    has_explicit = true;
                }
            }
        }
        if budget == 0 && !has_explicit {
            return Ok(());
        }

        let cols = if ncols == 0 {
            &[]
        } else {
            slice::from_raw_parts(cols_ptr, ncols)
        };
        let gs = slice::from_raw_parts(gstart, ng + 1);
        let lead = if nsort > 0 && !sort_cols.is_null() {
            usize::from(*sort_cols)
        } else {
            usize::MAX
        };
        let meta = maxalign64(((ng as u64) + 1) * 4 + (ng as u64));
        let mut exact_used = core::mem::size_of::<SkipIndexHeader>() as u64;

        let mut b = Builder {
            ng,
            streams: Vec::new(),
            bytes: 0,
            explicit_bytes: 0,
            tab: vec![0u64; TAB_N],
            tris: vec![0u32; SKIP_TRIGRAM_SATURATE + 1],
            tri_tab: vec![0u32; TRI_TAB_N],
            sidx: vec![-1i32; ncols.max(1) * (SKIP_NKINDS + 1)],
        };
        let mut empty: Vec<Option<Vec<bool>>> = vec![None; ncols];
        let mut cands: Vec<Candidate> = Vec::new();

        for c in 0..ncols {
            let col = &cols[c];
            let decl = if skip_decl.is_null() {
                0
            } else {
                *skip_decl.add(c)
            };
            let exp_bloom = (decl & SKIP_DECL_BLOOM) != 0;
            let exp_trigram = (decl & SKIP_DECL_TRIGRAM) != 0;
            if !col_eligible(col) || (budget == 0 && !exp_bloom && !exp_trigram) {
                continue;
            }
            let dict = if dicts.is_null() {
                core::ptr::null()
            } else {
                *dicts.add(c)
            };
            let small_dict = !dict.is_null() && ((*dict).n as usize) <= SKIP_DICT_MAX;
            let mut coded = *col;
            if coded.dcode.is_null()
                && coded.pdict.is_null()
                && !dict.is_null()
                && !(*dict).row_codes.is_null()
            {
                coded.dcode = (*dict).row_codes;
            }
            let prev_ns = b.streams.len();
            let mut wide = vec![false; ng];
            let mut text = vec![false; ng];
            let mut col_empty = vec![false; ng];
            for g in 0..ng {
                let sl = colin_slice(&coded, gs[g] as usize);
                let n = (gs[g + 1] - gs[g]) as usize;
                if budget > 0 && exact_used < auto_cap {
                    let (is_wide, is_emp) = if col.kind == (SIFT_CELL_INT as i32) {
                        int_granule(&mut b, c, g, &sl, n)
                    } else {
                        str_granule(&mut b, c, g, &sl, n, dict)
                    };
                    wide[g] = is_wide;
                    col_empty[g] = is_emp;
                } else {
                    let is_emp = granule_all_null(&sl, n);
                    col_empty[g] = is_emp;
                    wide[g] = !is_emp;
                }
                text[g] = col.kind == (SIFT_CELL_STR as i32)
                    && !col_empty[g]
                    && (exp_trigram || !small_dict);
            }
            empty[c] = Some(col_empty);
            for s in &b.streams[prev_ns..] {
                exact_used +=
                    (core::mem::size_of::<SkipColDesc>() as u64) + meta + (s.data.len() as u64);
            }
            let ndict = if dict.is_null() {
                u64::MAX
            } else {
                u64::from((*dict).n)
            };
            if exp_bloom {
                cands.push(Candidate {
                    col: c,
                    kind: SkipKind::BloomSb,
                    want: wide,
                    weight: 0,
                    is_explicit: true,
                });
            } else if budget > 0
                && (c != lead || col.kind == (SIFT_CELL_STR as i32))
                && sift_f2d_aux_bloom_ok(aux, ndict)
            {
                cands.push(Candidate {
                    col: c,
                    kind: SkipKind::BloomSb,
                    want: wide,
                    weight: 0,
                    is_explicit: false,
                });
            }
            let promoted = !promos.is_null() && (*promos.add(c)).kind != 0;
            if exp_trigram && col.kind == (SIFT_CELL_STR as i32) {
                cands.push(Candidate {
                    col: c,
                    kind: SkipKind::TrigramSb,
                    want: text,
                    weight: 0,
                    is_explicit: true,
                });
            } else if budget > 0
                && col.kind == (SIFT_CELL_STR as i32)
                && !small_dict
                && sift_f2d_aux_trigram_ok(aux, true, avg_len(col, nrows), promoted)
            {
                cands.push(Candidate {
                    col: c,
                    kind: SkipKind::TrigramSb,
                    want: text,
                    weight: 0,
                    is_explicit: false,
                });
            }
        }

        let mut total_weight = 0u64;
        for cd in &mut cands {
            if cd.is_explicit {
                cd.weight = cd.want.iter().filter(|&&w| w).count() as u32;
            } else {
                let mut w = 0u32;
                for g in 0..ng {
                    if cd.want[g] && (gs[g + 1] - gs[g]) as usize >= SKIP_FILTER_MIN_ROWS {
                        w += 1;
                    }
                }
                cd.weight = w;
                total_weight += u64::from(w);
            }
        }
        b.bytes = core::mem::size_of::<SkipIndexHeader>() as u64;
        for s in &b.streams {
            b.bytes += (core::mem::size_of::<SkipColDesc>() as u64) + meta + (s.data.len() as u64);
        }
        b.explicit_bytes = core::mem::size_of::<SkipIndexHeader>() as u64;

        for cd in &cands {
            if cd.is_explicit && cd.weight > 0 && b.explicit_bytes < exp_cap {
                let rem = exp_cap - b.explicit_bytes;
                filter_stream(&mut b, cols, gs, cd, rem)?;
            }
        }
        for pass in 0..3 {
            for cd in &cands {
                if cd.is_explicit {
                    continue;
                }
                let is_str = cols[cd.col].kind == (SIFT_CELL_STR as i32);
                let match_pass = match pass {
                    0 => is_str && cd.kind == SkipKind::BloomSb,
                    1 => is_str && cd.kind == SkipKind::TrigramSb,
                    _ => !is_str,
                };
                if match_pass {
                    if cd.weight == 0 {
                        continue;
                    }
                    if b.bytes < auto_cap && total_weight > 0 {
                        let share = (auto_cap - b.bytes) * u64::from(cd.weight) / total_weight;
                        filter_stream(&mut b, cols, gs, cd, share)?;
                    }
                    total_weight -= u64::from(cd.weight);
                }
            }
        }

        if b.streams.is_empty() {
            return Ok(());
        }
        b.streams.sort_by_key(|s| (s.col, s.kind));
        let nslots = b.streams.len();
        let hdr_sz = core::mem::size_of::<SkipIndexHeader>() as u64;
        let desc_sz = core::mem::size_of::<SkipColDesc>() as u64;
        let at = hdr_sz + (nslots as u64) * desc_sz;
        let mut auto_used = 0u64;
        let mut descs: Vec<SkipColDesc> = Vec::with_capacity(nslots);
        let mut body: Vec<u8> = Vec::new();

        for s in &mut b.streams {
            let stream_bytes = meta + (s.data.len() as u64);
            let body_len = body.len() as u64;
            if s.is_explicit {
                if at + body_len + stream_bytes > exp_cap {
                    continue;
                }
            } else if at + auto_used + stream_bytes > auto_cap
                || at + body_len + stream_bytes > off_max
                || at + body_len + stream_bytes > exp_cap
            {
                continue;
            } else {
                auto_used += stream_bytes;
            }
            if let Some(ref emp) = empty[usize::from(s.col)] {
                for (g, &is_empty) in emp.iter().enumerate().take(ng) {
                    if is_empty {
                        s.flags[g] = SKIP_GRAN_EMPTY;
                    }
                }
            }
            descs.push(SkipColDesc {
                col: s.col,
                kind: s.kind,
                flags: if s.is_explicit { SKIP_DESC_EXPLICIT } else { 0 },
                param: s.param,
                pad: 0,
                meta_off: (at + body_len) as u32,
                data_off: (at + body_len + meta) as u32,
            });
            let mut off = 0u32;
            for g in 0..=ng {
                body.extend_from_slice(&off.to_le_bytes());
                if g < ng && s.flags[g] == SKIP_GRAN_PRESENT {
                    off += s.plen[g];
                }
            }
            body.extend_from_slice(&s.flags);
            let pad = ((body.len() + 7) & !7) - body.len();
            body.resize(body.len() + pad, 0);
            body.extend_from_slice(&s.data);
        }

        if descs.is_empty() {
            return Ok(());
        }
        let kept = descs.len();
        let shift = ((nslots - kept) as u32) * (desc_sz as u32);
        for d in &mut descs {
            d.meta_off -= shift;
            d.data_off -= shift;
        }
        let h = SkipIndexHeader {
            magic: SKIP_MAGIC,
            version: SKIP_VERSION,
            flags: 0,
            nentries: kept as u32,
            ngranules: ng as u32,
            reserved: [0; 4],
        };
        let mut hbytes = [0u8; 32];
        hbytes[0..4].copy_from_slice(&h.magic.to_le_bytes());
        hbytes[4..6].copy_from_slice(&h.version.to_le_bytes());
        hbytes[6..8].copy_from_slice(&h.flags.to_le_bytes());
        hbytes[8..12].copy_from_slice(&h.nentries.to_le_bytes());
        hbytes[12..16].copy_from_slice(&h.ngranules.to_le_bytes());
        let mut out_bytes = Vec::with_capacity(32 + kept * (desc_sz as usize) + body.len());
        out_bytes.extend_from_slice(&hbytes);
        for d in &descs {
            out_bytes.extend_from_slice(&d.col.to_le_bytes());
            out_bytes.push(d.kind);
            out_bytes.push(d.flags);
            out_bytes.extend_from_slice(&d.param.to_le_bytes());
            out_bytes.extend_from_slice(&d.pad.to_le_bytes());
            out_bytes.extend_from_slice(&d.meta_off.to_le_bytes());
            out_bytes.extend_from_slice(&d.data_off.to_le_bytes());
        }
        out_bytes.extend_from_slice(&body);
        let mut eb = SiftErrBuf::zeroed();
        let st =
            sift_f2d_part_buf_append_try(out, out_bytes.as_ptr(), out_bytes.len() as u64, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        *built_out = true;
        Ok(())
    }
}
