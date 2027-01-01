use crate::f2::storage::abi::base::{
    CColIn, CColPromo, CDictEnc, CPartBuf, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_BOOL,
    SIFT_CHINT_NUM64, SIFT_CHINT_UUID, SIFT_CHINT_VIEW, sift_f2d_aux_skip_budget, sift_f2d_aux_skip_caps,
    sift_f2d_limit_skip_off_max, sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::granule::maxalign64;
use crate::f2::storage::abi::structs::CSiftRows;
use core::ffi::{c_char, c_int};
use sift_f2_part::skip_streams::{
    IntGranuleSkip, SKIP_HASH_TAB_N as TAB_N, SKIP_TRI_CANCEL_BYTES as TRI_CANCEL_BYTES, SKIP_TRI_TAB_N as TRI_TAB_N,
    SkipBuilderCore as Builder, SkipCandidate as Candidate, SkipStream as Stream, build_int_granule_skip,
    encode_dict_bitset_payload, encode_exact_hash_payload,
};
use sift_granule::skip::{
    SKIP_DECL_BLOOM, SKIP_DECL_TRIGRAM, SKIP_DESC_EXPLICIT, SKIP_DICT_MAX, SKIP_EXACT_HASHES, SKIP_EXACT_MAX,
    SKIP_FILTER_MIN_ROWS, SKIP_GRAN_EMPTY, SKIP_GRAN_PRESENT, SKIP_MAGIC, SKIP_NKINDS, SKIP_TRIGRAM_MAX_BLOCKS,
    SKIP_TRIGRAM_SATURATE, SKIP_VERSION, SkipColDesc, SkipIndexHeader, SkipKind, skip_hash_bytes, skip_hash_i64,
    skip_hash_trigram, skip_trigram,
};
use sift_sketches::sbbf::nblocks as sbbf_nblocks;
use sift_sketches::{SBBF_BPK, SBBF_BPK_LEAN, Sbbf};
pub(crate) unsafe fn needs_dict_bitset(decl: *const u8, col: usize, nd: u32) -> bool {
    nd as usize <= SKIP_DICT_MAX && !decl.is_null() && unsafe { *decl.add(col) & SKIP_DECL_BLOOM != 0 }
}
#[inline]
fn col_eligible(c: &CColIn) -> bool {
    if c.group1 > 0 || !c.eoff.is_null() {
        return false;
    }
    if c.kind == (SIFT_CELL_INT as i32) {
        matches!(c.hint, SIFT_CHINT_AUTO | SIFT_CHINT_NUM64 | SIFT_CHINT_BOOL)
    } else {
        c.kind == (SIFT_CELL_STR as i32) && matches!(c.hint, SIFT_CHINT_AUTO | SIFT_CHINT_VIEW | SIFT_CHINT_UUID)
    }
}
enum SkipColData<'a> {
    Int(&'a [i64]),
    Str(Vec<&'a [u8]>),
    Dict { codes: &'a [u32], strings: Vec<&'a [u8]> },
}
struct SkipColumn<'a> {
    nulls: &'a [bool],
    data: SkipColData<'a>,
    slen: &'a [u32],
}
impl<'a> SkipColumn<'a> {
    unsafe fn from_col(c: &CColIn, nrows: usize) -> Self {
        unsafe {
            let str_vec = |p: *const *const c_char, l: *const u32, n: usize| -> Vec<&'a [u8]> {
                sift_pg_base::guard::opt_slice(p, n)
                    .iter()
                    .zip(sift_pg_base::guard::opt_slice(l, n))
                    .map(|(&s, &len)| {
                        if len == 0 || s.is_null() {
                            &[][..]
                        } else {
                            sift_pg_base::guard::opt_slice(s.cast(), len as usize)
                        }
                    })
                    .collect()
            };
            let nulls = if c.isnull.is_null() { &[] } else { sift_pg_base::guard::opt_slice(c.isnull, nrows) };
            let slen = if c.slen.is_null() { &[] } else { sift_pg_base::guard::opt_slice(c.slen, nrows) };
            let data = if c.kind == (SIFT_CELL_INT as i32) {
                SkipColData::Int(if c.i.is_null() { &[] } else { sift_pg_base::guard::opt_slice(c.i, nrows) })
            } else if !c.s.is_null() {
                SkipColData::Str(str_vec(c.s, c.slen, nrows))
            } else {
                let codes = if c.dcode.is_null() { &[] } else { sift_pg_base::guard::opt_slice(c.dcode, nrows) };
                let strings = c.pdict.as_ref().map_or_else(Vec::new, |pd| str_vec(pd.p, pd.len, pd.n as usize));
                SkipColData::Dict { codes, strings }
            };
            Self { nulls, data, slen }
        }
    }
    #[inline]
    fn is_null(&self, r: usize) -> bool {
        self.nulls.get(r).copied().unwrap_or(false)
    }
    #[inline]
    fn str_at(&self, r: usize) -> &'a [u8] {
        match &self.data {
            SkipColData::Str(s) => s[r],
            SkipColData::Dict { codes, strings } => strings[codes[r] as usize],
            SkipColData::Int(_) => &[],
        }
    }
    #[inline]
    fn row_hash(&self, r: usize) -> u64 {
        match &self.data {
            SkipColData::Int(vals) => skip_hash_i64(vals[r]),
            _ => skip_hash_bytes(self.str_at(r)),
        }
    }
    #[inline]
    fn int_at(&self, r: usize) -> i64 {
        match &self.data {
            SkipColData::Int(vals) => vals[r],
            _ => 0,
        }
    }
    fn all_null(&self, from: usize, n: usize) -> bool {
        if self.nulls.is_empty() { n == 0 } else { self.nulls[from..from + n].iter().all(|&is_n| is_n) }
    }
    fn avg_len(&self, nrows: usize) -> u64 {
        if self.slen.is_empty() {
            return 0;
        }
        let (mut bytes, mut cnt) = (0u64, 0u64);
        for (i, &l) in self.slen.iter().enumerate().take(nrows.min(4096)) {
            if cnt >= 1024 {
                break;
            }
            if !self.is_null(i) {
                bytes += u64::from(l);
                cnt += 1;
            }
        }
        bytes.checked_div(cnt).unwrap_or(0)
    }
}
fn distinct_hashes(b: &mut Builder, c: &SkipColumn<'_>, from: usize, n: usize, cap: usize) -> usize {
    b.distinct_hashes_with(n, cap, |r| if c.is_null(from + r) { None } else { Some(c.row_hash(from + r)) })
}
fn table_sorted(b: &Builder, out: &mut [u64]) -> usize {
    b.table_sorted(out)
}
fn int_granule(b: &mut Builder, col: usize, g: usize, c: &SkipColumn<'_>, from: usize, n: usize) -> (bool, bool) {
    match build_int_granule_skip(n, |r| if c.is_null(from + r) { None } else { Some(c.int_at(from + r)) }) {
        IntGranuleSkip::AllNull => (false, true),
        IntGranuleSkip::Bitset64(pay) => {
            let si = b.stream_of(col, SkipKind::IntBitset64, 0);
            b.streams[si].put(g, &pay);
            (false, false)
        }
        IntGranuleSkip::ExactSet(pay) => {
            let si = b.stream_of(col, SkipKind::ExactSet, 0);
            b.streams[si].put(g, &pay);
            (false, false)
        }
        IntGranuleSkip::NeedsBloom => (true, false),
    }
}
fn str_granule(
    b: &mut Builder,
    col: usize,
    g: usize,
    c: &SkipColumn<'_>,
    from: usize,
    n: usize,
    dcode: &[u32],
    dict_lookup: Option<(usize, &dyn Fn(&[u8]) -> u32)>,
) -> (bool, bool) {
    if c.all_null(from, n) {
        return (false, true);
    }
    if let Some((dn, lookup)) = dict_lookup
        && dn <= SKIP_DICT_MAX
        && b.ng > 1
    {
        let (nwords, pay) = encode_dict_bitset_payload(dn, n, |r| {
            let row = from + r;
            if c.is_null(row) {
                return None;
            }
            Some(if !dcode.is_empty() { dcode[row] as usize } else { lookup(c.str_at(row)) as usize })
        });
        let si = b.stream_of(col, SkipKind::DictBitset, nwords);
        b.streams[si].put(g, &pay);
        return (false, false);
    }
    let nd = distinct_hashes(b, c, from, n, SKIP_EXACT_MAX);
    if nd > SKIP_EXACT_MAX {
        return (true, false);
    }
    let mut h = [0u64; SKIP_EXACT_MAX];
    let m = table_sorted(b, &mut h);
    let pay = encode_exact_hash_payload(&h[..m]);
    let si = b.stream_of(col, SkipKind::ExactSet, SKIP_EXACT_HASHES);
    b.streams[si].put(g, &pay);
    (false, false)
}
fn put_unsaturated(s: &mut Stream, g: usize, blocks: &[u8]) {
    s.put_unsaturated(g, blocks);
}
fn bloom_granule(
    b: &mut Builder,
    s: &mut Stream,
    g: usize,
    c: &SkipColumn<'_>,
    from: usize,
    n: usize,
    bpk: u32,
    is_explicit: bool,
) {
    if !is_explicit && n < SKIP_FILTER_MIN_ROWS {
        return;
    }
    let nd = distinct_hashes(b, c, from, n, TAB_N);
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
    c: &SkipColumn<'_>,
    from: usize,
    n: usize,
) -> Result<Option<usize>, sift_host::SiftError> {
    b.tri_tab.fill(0);
    let (mut nt, mut bytes_since_check) = (0usize, 0usize);
    let dict_info = match &c.data {
        SkipColData::Dict { codes, strings } => Some((*codes, strings.len())),
        _ => None,
    };
    let mut seen_codes = dict_info.map_or_else(Vec::new, |(_, dn)| vec![0u64; dn.div_ceil(64)]);
    for r in 0..n {
        let row = from + r;
        if c.is_null(row) {
            continue;
        }
        if let Some((codes, _)) = dict_info {
            let code = codes[row] as usize;
            let (w, bit) = (code >> 6, 1u64 << (code & 63));
            if let Some(slot) = seen_codes.get_mut(w) {
                if (*slot & bit) != 0 {
                    continue;
                }
                *slot |= bit;
            }
        }
        let s = c.str_at(row);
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
fn trigram_granule(
    b: &mut Builder,
    s: &mut Stream,
    g: usize,
    c: &SkipColumn<'_>,
    from: usize,
    n: usize,
    bpk: u32,
    is_explicit: bool,
) -> Result<(), sift_host::SiftError> {
    if !is_explicit && n < SKIP_FILTER_MIN_ROWS {
        return Ok(());
    }
    let Some(nt) = distinct_trigrams(b, c, from, n)? else {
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
    col: &SkipColumn<'_>,
    gstart: &[c_int],
    cd: &Candidate,
    bpk: u32,
) -> Result<Stream, sift_host::SiftError> {
    let mut s = Stream::new(b.ng, cd.col as u16, cd.kind as u8, bpk as u16);
    s.is_explicit = cd.is_explicit;
    for g in 0..b.ng {
        if !cd.want[g] {
            continue;
        }
        let from = gstart[g] as usize;
        let n = (gstart[g + 1] - gstart[g]) as usize;
        if cd.kind == SkipKind::BloomSb {
            bloom_granule(b, &mut s, g, col, from, n, bpk, cd.is_explicit);
        } else {
            trigram_granule(b, &mut s, g, col, from, n, bpk, cd.is_explicit)?;
        }
    }
    Ok(s)
}
fn filter_stream(
    b: &mut Builder,
    col: &SkipColumn<'_>,
    gstart: &[c_int],
    cd: &Candidate,
    budget: u64,
) -> Result<(), sift_host::SiftError> {
    let overhead = (core::mem::size_of::<SkipColDesc>() as u64) + maxalign64(((b.ng as u64) + 1) * 4 + (b.ng as u64));
    let payload_budget = budget.saturating_sub(overhead);
    if payload_budget == 0 {
        return Ok(());
    }
    let mut s = filter_build(b, col, gstart, cd, SBBF_BPK)?;
    if (s.data.len() as u64) > payload_budget {
        s = filter_build(b, col, gstart, cd, SBBF_BPK_LEAN)?;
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
pub unsafe extern "C" fn sift_skip_decl_take(pp: *mut *const c_char) -> u8 {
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

pub unsafe fn sift_rs_skip_build(
    rows: *const CSiftRows,
    gstart: *const c_int,
    ng_in: c_int,
    dicts: *const *const CDictEnc,
    promos: *const CColPromo,
    aux: Option<&crate::f2::storage::meta::aux_budget::SiftAuxBudget>,
    out: *mut CPartBuf,
    built_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *built_out = false;
        if rows.is_null() || gstart.is_null() || ng_in <= 0 {
            return Ok(());
        }
        let r = &*rows.cast::<CSiftRows>();
        let (nrows, ncols) = (r.nrows as usize, r.ncols as usize);
        let cols_ptr = r.cols.cast::<CColIn>();
        let (sort_cols, nsort, skip_decl) = (r.sort_cols, r.nsort, r.skip_decl);
        let ng = ng_in as usize;
        let budget = sift_f2d_aux_skip_budget(aux);
        let off_max = sift_f2d_limit_skip_off_max();
        let (mut auto_cap, mut exp_cap) = (0u64, 0u64);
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
        let cols = if ncols == 0 { &[] } else { sift_pg_base::guard::opt_slice(cols_ptr, ncols) };
        let gs = sift_pg_base::guard::opt_slice(gstart, ng + 1);
        let lead = if nsort > 0 && !sort_cols.is_null() { usize::from(*sort_cols) } else { usize::MAX };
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
        let mut views: Vec<Option<SkipColumn<'_>>> = (0..ncols).map(|_| None).collect();
        let mut cands: Vec<Candidate> = Vec::new();
        for c in 0..ncols {
            let col = &cols[c];
            let decl = if skip_decl.is_null() { 0 } else { *skip_decl.add(c) };
            let exp_bloom = (decl & SKIP_DECL_BLOOM) != 0;
            let exp_trigram = (decl & SKIP_DECL_TRIGRAM) != 0;
            if !col_eligible(col) || (budget == 0 && !exp_bloom && !exp_trigram) {
                continue;
            }
            let dict = if dicts.is_null() { core::ptr::null() } else { *dicts.add(c) };
            let dictionary = dict.as_ref();
            let small_dict = dictionary.is_some_and(|d| d.n as usize <= SKIP_DICT_MAX);
            let view = SkipColumn::from_col(col, nrows);
            let dcode_ptr = if !col.dcode.is_null() {
                col.dcode
            } else if col.pdict.is_null() {
                dictionary.map_or(core::ptr::null(), |d| d.row_codes)
            } else {
                core::ptr::null()
            };
            let dcode = if dcode_ptr.is_null() { &[][..] } else { sift_pg_base::guard::opt_slice(dcode_ptr, nrows) };
            let lookup_fn = |s: &[u8]| {
                sift_pg_col::gran::tramps::gran_result_out(None, 0, |out| {
                    *out = crate::storage::granule::enc_str::dict::dict_code_impl(
                        &*dict.cast(),
                        s.as_ptr().cast(),
                        s.len() as u32,
                    )?;
                    Ok(())
                })
            };
            let dict_lookup: Option<(usize, &dyn Fn(&[u8]) -> u32)> =
                dictionary.map(|d| (d.n as usize, &lookup_fn as &dyn Fn(&[u8]) -> u32));
            let prev_ns = b.streams.len();
            let mut wide = vec![false; ng];
            let mut text = vec![false; ng];
            let mut col_empty = vec![false; ng];
            for g in 0..ng {
                let from = gs[g] as usize;
                let n = (gs[g + 1] - gs[g]) as usize;
                if budget > 0 && exact_used < auto_cap {
                    let (is_wide, is_emp) = if col.kind == (SIFT_CELL_INT as i32) {
                        int_granule(&mut b, c, g, &view, from, n)
                    } else {
                        str_granule(&mut b, c, g, &view, from, n, dcode, dict_lookup)
                    };
                    wide[g] = is_wide;
                    col_empty[g] = is_emp;
                } else {
                    let is_emp = view.all_null(from, n);
                    col_empty[g] = is_emp;
                    wide[g] = !is_emp;
                }
                text[g] = col.kind == (SIFT_CELL_STR as i32) && !col_empty[g] && (exp_trigram || !small_dict);
            }
            empty[c] = Some(col_empty);
            for s in &b.streams[prev_ns..] {
                exact_used += (core::mem::size_of::<SkipColDesc>() as u64) + meta + (s.data.len() as u64);
            }
            let ndict = dictionary.map_or(u64::MAX, |d| u64::from(d.n));
            if exp_bloom {
                cands.push(Candidate { col: c, kind: SkipKind::BloomSb, want: wide, weight: 0, is_explicit: true });
            } else if budget > 0
                && (c != lead || col.kind == (SIFT_CELL_STR as i32))
                && aux.is_some_and(|b| crate::f2::storage::meta::aux_budget::sift_aux_bloom_ok(b, ndict))
            {
                cands.push(Candidate { col: c, kind: SkipKind::BloomSb, want: wide, weight: 0, is_explicit: false });
            }
            let promoted = !promos.is_null() && (*promos.add(c)).kind != 0;
            if exp_trigram && col.kind == (SIFT_CELL_STR as i32) {
                cands.push(Candidate { col: c, kind: SkipKind::TrigramSb, want: text, weight: 0, is_explicit: true });
            } else if budget > 0
                && col.kind == (SIFT_CELL_STR as i32)
                && !small_dict
                && aux.is_some_and(|b| {
                    crate::f2::storage::meta::aux_budget::sift_aux_trigram_ok(b, true, view.avg_len(nrows), promoted)
                })
            {
                cands.push(Candidate { col: c, kind: SkipKind::TrigramSb, want: text, weight: 0, is_explicit: false });
            }
            views[c] = Some(view);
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
                if let Some(ref view) = views[cd.col] {
                    filter_stream(&mut b, view, gs, cd, rem)?;
                }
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
                        if let Some(ref view) = views[cd.col] {
                            filter_stream(&mut b, view, gs, cd, share)?;
                        }
                    }
                    total_weight -= u64::from(cd.weight);
                }
            }
        }
        if b.streams.is_empty() {
            return Ok(());
        }
        sift_host::sort::sort_by_key(&mut b.streams[..], |s| (s.col, s.kind));
        let nslots = b.streams.len();
        let hdr_sz = core::mem::size_of::<SkipIndexHeader>() as u64;
        let desc_sz = core::mem::size_of::<SkipColDesc>() as u64;
        let (at, mut auto_used) = (hdr_sz + (nslots as u64) * desc_sz, 0u64);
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
        sift_f2d_part_buf_append_try(out, out_bytes.as_ptr(), out_bytes.len() as u64)?;
        *built_out = true;
        Ok(())
    }
}
