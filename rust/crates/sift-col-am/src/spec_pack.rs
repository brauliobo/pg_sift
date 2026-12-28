//! Pure-Rust integer stream codecs for `SiftAggExt` and `SiftAggSpec`
//! (`src/agg/inset/spec_host.c`).

pub(crate) const MAX_KEYS: usize = 32;
pub(crate) const MAX_DCOLS: usize = 8;
pub(crate) const STAR_MAX_KEYS: usize = 8;
pub(crate) const STAR_MAX_PAY: usize = 16;
pub(crate) const XELEM_COLS: usize = 16;
pub(crate) const XCMPS: usize = 4;

/// Portable mirror of `SiftAggCol` (44 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecCol {
    pub attno: i32,
    pub typid: u32,
    pub scale: i32,
    pub jleaf: i32,
    pub jmember: i32,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub src: i32,
    pub dim: i32,
    pub slot: i32,
    pub derive: i32,
    pub collid: u32,
}

/// Portable mirror of `SiftAggBin` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecBin {
    pub key: i32,
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub status: i32,
}

/// Portable mirror of `SiftAggFunc`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecFunc {
    pub nargs: i32,
    pub key: [i32; MAX_KEYS],
}

/// Portable mirror of `SiftAggXSeries`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecXSeries {
    pub lo: i32,
    pub hi: i32,
    pub step: i64,
    pub typid: u32,
    pub left: bool,
}

/// Portable mirror of `SiftAggXCmp`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecXCmp {
    pub op: i32,
    pub elem: i32,
    pub outer: i32,
    pub outer_type: u32,
    pub group: i32,
}

/// Portable mirror of `SiftAggXTest`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecXTest {
    pub need: i32,
    pub nullable: bool,
    pub joined: bool,
    pub stream: i32,
    pub doc_leaf: i32,
    pub dim: i32,
    pub ndims: i32,
    pub stage: i32,
    pub ncmps: i32,
    pub cmp: [SpecXCmp; XCMPS],
}

/// Portable mirror of `SiftAggXElem` (with `key` opaque pointer represented as `usize`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecXElem {
    pub fn_kind: i32,
    pub attno: i32,
    pub typid: u32,
    pub group_leaf: i32,
    pub image: i32,
    pub key_ptr: usize,
    pub left: bool,
    pub semi: bool,
    pub vread: i32,
    pub ncols: i32,
    pub col_leaf: [i32; XELEM_COLS],
    pub col_type: [u32; XELEM_COLS],
    pub col_kind: [bool; XELEM_COLS],
    pub col_valid_type: [u32; XELEM_COLS],
}

/// Portable mirror of `SiftAggXDim` (with `scope_keys` opaque pointer represented as `usize`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecXDim {
    pub mode: i32,
    pub first_row: bool,
    pub probed: bool,
    pub at_most_one: bool,
    pub nkeys: i32,
    pub null_safe: u32,
    pub guard_dims: u32,
    pub guard_any_row: u32,
    pub fatt: [i32; STAR_MAX_KEYS],
    pub ftype: [u32; STAR_MAX_KEYS],
    pub fsrc: [i32; STAR_MAX_KEYS],
    pub fdim: [i32; STAR_MAX_KEYS],
    pub fslot: [i32; STAR_MAX_KEYS],
    pub kx: [i32; STAR_MAX_KEYS],
    pub kres: [i32; STAR_MAX_KEYS],
    pub ktype: [u32; STAR_MAX_KEYS],
    pub kcol: [i16; STAR_MAX_KEYS],
    pub kvarno: [u32; STAR_MAX_KEYS],
    pub npay: i32,
    pub pcol: [i16; STAR_MAX_PAY],
    pub ptype: [u32; STAR_MAX_PAY],
    pub span: f64,
    pub plan_rows: f64,
    pub sparse: bool,
    pub pvarno: [u32; STAR_MAX_PAY],
    pub pres: [i32; STAR_MAX_PAY],
    pub prow_ref: u32,
    pub scope_summary_oid: u32,
    pub scope_ord: i32,
    pub scope_keys_ptr: usize,
}

/// Portable mirror of `SiftAggCall` (with `sep` opaque pointer represented as `usize`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SpecCall {
    pub kind: i32,
    pub arg: SpecCol,
    pub arg2: SpecCol,
    pub nxcols: i32,
    pub xcol: [SpecCol; MAX_DCOLS - 1],
    pub fclause: i32,
    pub dist_fuse_key: i16,
    pub restype: u32,
    pub sep_ptr: usize,
}

#[inline]
pub fn pack_col(c: &SpecCol, out: &mut Vec<i32>) {
    let flags = i32::from(c.jtype) | (i32::from(c.jsonb_cast) << 1) | (i32::from(c.jint) << 2);
    out.extend_from_slice(&[
        c.attno,
        c.typid as i32,
        c.scale,
        c.jleaf,
        c.jmember,
        flags,
        c.src,
        c.dim,
        c.slot,
        c.collid as i32,
        c.derive,
    ]);
}

#[inline]
pub fn unpack_col(inp: &[i32], at: &mut usize) -> SpecCol {
    let [
        attno,
        typid,
        scale,
        jleaf,
        jmember,
        flags,
        src,
        dim,
        slot,
        collid,
        derive,
    ] = std::array::from_fn(|i| inp[*at + i]);
    *at += 11;
    SpecCol {
        attno,
        typid: typid as u32,
        scale,
        jleaf,
        jmember,
        jtype: flags & 1 != 0,
        jsonb_cast: flags & 2 != 0,
        jint: flags & 4 != 0,
        src,
        dim,
        slot,
        collid: collid as u32,
        derive,
    }
}

#[inline]
pub fn pack_bin(b: &SpecBin, out: &mut Vec<i32>) {
    let s = b.stride_us as u64;
    let o = b.origin as u64;
    let flags = i32::from(b.date_source) | (i32::from(b.out_date) << 1);
    out.extend_from_slice(&[
        b.key,
        s as u32 as i32,
        (s >> 32) as u32 as i32,
        o as u32 as i32,
        (o >> 32) as u32 as i32,
        flags,
        b.status,
        0,
    ]);
}

#[inline]
pub fn unpack_bin(inp: &[i32], at: &mut usize) -> SpecBin {
    let s = &inp[*at..*at + 8];
    *at += 8;
    let stride = (u64::from(s[1] as u32) | (u64::from(s[2] as u32) << 32)) as i64;
    let origin = (u64::from(s[3] as u32) | (u64::from(s[4] as u32) << 32)) as i64;
    SpecBin {
        key: s[0],
        stride_us: stride,
        origin,
        date_source: (s[5] & 1) != 0,
        out_date: (s[5] & 2) != 0,
        status: s[6],
    }
}

#[inline]
fn push_i64(out: &mut Vec<i32>, v: i64) {
    let u = v as u64;
    out.push(u as u32 as i32);
    out.push((u >> 32) as u32 as i32);
}

#[inline]
fn take_i64(inp: &[i32], at: &mut usize) -> i64 {
    let lo = u64::from(inp[*at] as u32);
    let hi = u64::from(inp[*at + 1] as u32);
    *at += 2;
    (lo | (hi << 32)) as i64
}

/// Reads a count-prefixed run of records into `out`, returning the stored count.
fn take_run<T>(
    inp: &[i32],
    at: &mut usize,
    out: &mut [T],
    unpack: impl Fn(&[i32], &mut usize) -> T,
) -> i32 {
    let n = inp[*at];
    *at += 1;
    for slot in out.iter_mut().take(n.max(0) as usize) {
        *slot = unpack(inp, at);
    }
    n
}

fn pack_elem(e: &SpecXElem, out: &mut Vec<i32>) {
    out.extend_from_slice(&[
        e.fn_kind,
        e.attno,
        e.typid as i32,
        e.group_leaf,
        i32::from(e.left),
        i32::from(e.semi),
        e.vread,
        e.ncols,
        e.image,
    ]);
    for c in 0..e.ncols.max(0) as usize {
        out.extend_from_slice(&[
            e.col_leaf[c],
            e.col_type[c] as i32,
            i32::from(e.col_kind[c]),
            e.col_valid_type[c] as i32,
        ]);
    }
}

fn unpack_elem(inp: &[i32], at: &mut usize, e: &mut SpecXElem) {
    let a = *at;
    *e = SpecXElem {
        fn_kind: inp[a],
        attno: inp[a + 1],
        typid: inp[a + 2] as u32,
        group_leaf: inp[a + 3],
        left: inp[a + 4] != 0,
        semi: inp[a + 5] != 0,
        vread: inp[a + 6],
        ncols: inp[a + 7],
        image: inp[a + 8],
        ..SpecXElem::default()
    };
    *at = a + 9;
    for c in 0..e.ncols.max(0) as usize {
        e.col_leaf[c] = inp[*at];
        e.col_type[c] = inp[*at + 1] as u32;
        e.col_kind[c] = inp[*at + 2] != 0;
        e.col_valid_type[c] = inp[*at + 3] as u32;
        *at += 4;
    }
}

/// Packs `SiftAggExt`'s integer stream identically to `ext_pack`.
pub fn pack_ext_ints(
    dims: &[SpecXDim],
    rcols: &[SpecCol],
    tail: &[i32; 17],
    series: &SpecXSeries,
    elem: &SpecXElem,
    streams: &[SpecXElem],
    tests: &[SpecXTest],
) -> Vec<i32> {
    let mut out = Vec::with_capacity(128);
    out.push(dims.len() as i32);
    for xd in dims {
        let plan_rows = if xd.plan_rows > 0.0 {
            xd.plan_rows.min(f64::from(u32::MAX)) as u32 as i32
        } else {
            0
        };
        out.extend_from_slice(&[
            xd.mode,
            i32::from(xd.first_row),
            i32::from(xd.sparse),
            i32::from(xd.probed),
            xd.nkeys,
            xd.null_safe as i32,
            xd.guard_dims as i32,
            xd.guard_any_row as i32,
            i32::from(xd.at_most_one),
            xd.prow_ref as i32,
            xd.scope_summary_oid as i32,
            xd.scope_ord,
            plan_rows,
        ]);
        for k in 0..xd.nkeys.max(0) as usize {
            out.extend_from_slice(&[
                xd.fatt[k],
                xd.ftype[k] as i32,
                xd.ktype[k] as i32,
                i32::from(xd.kcol[k]),
                xd.fsrc[k],
                xd.fdim[k],
                xd.fslot[k],
                xd.kvarno[k] as i32,
                xd.kx[k],
                xd.kres[k],
            ]);
        }
        out.push(xd.npay);
        for c in 0..xd.npay.max(0) as usize {
            out.extend_from_slice(&[
                i32::from(xd.pcol[c]),
                xd.ptype[c] as i32,
                xd.pvarno[c] as i32,
                xd.pres[c],
            ]);
        }
    }
    out.push(rcols.len() as i32);
    for rc in rcols {
        pack_col(rc, &mut out);
    }
    out.extend_from_slice(tail);
    out.push(series.lo);
    out.push(series.hi);
    push_i64(&mut out, series.step);
    out.push(series.typid as i32);
    out.push(i32::from(series.left));
    pack_elem(elem, &mut out);
    for st in streams {
        pack_elem(st, &mut out);
    }
    for xt in tests {
        out.extend_from_slice(&[
            xt.need,
            i32::from(xt.nullable),
            xt.stream,
            xt.doc_leaf,
            xt.ncmps,
            i32::from(xt.joined),
            xt.dim,
            xt.ndims,
            xt.stage,
        ]);
        for c in 0..xt.ncmps.max(0) as usize {
            let cmp = &xt.cmp[c];
            out.extend_from_slice(&[
                cmp.op,
                cmp.elem,
                cmp.outer,
                cmp.outer_type as i32,
                cmp.group,
            ]);
        }
    }
    out
}

#[derive(Debug)]
pub struct UnpackExtIntsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub inp: &'a0 [i32],
    pub dims: &'a1 mut [SpecXDim],
    pub ndims_out: &'a2 mut i32,
    pub rcols: &'a3 mut [SpecCol],
    pub nrcol_out: &'a4 mut i32,
    pub tail_out: &'a5 mut [i32; 17],
    pub series_out: &'a6 mut SpecXSeries,
    pub elem_out: &'a7 mut SpecXElem,
    pub streams_out: &'a8 mut [SpecXElem],
    pub tests_out: &'a9 mut [SpecXTest],
}
/// Unpacks `SiftAggExt`'s integer stream identically to `ext_unpack`.
pub fn unpack_ext_ints(
    UnpackExtIntsArgs {
        inp,
        dims,
        ndims_out,
        rcols,
        nrcol_out,
        tail_out,
        series_out,
        elem_out,
        streams_out,
        tests_out,
    }: UnpackExtIntsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    let mut at = 0usize;
    let ndims = inp[at];
    at += 1;
    *ndims_out = ndims;
    for xd in dims.iter_mut().take(ndims.max(0) as usize) {
        xd.mode = inp[at];
        xd.first_row = inp[at + 1] != 0;
        xd.sparse = inp[at + 2] != 0;
        xd.probed = inp[at + 3] != 0;
        xd.nkeys = inp[at + 4];
        xd.null_safe = inp[at + 5] as u32;
        xd.guard_dims = inp[at + 6] as u32;
        xd.guard_any_row = inp[at + 7] as u32;
        xd.at_most_one = inp[at + 8] != 0;
        xd.prow_ref = inp[at + 9] as u32;
        xd.scope_summary_oid = inp[at + 10] as u32;
        xd.scope_ord = inp[at + 11];
        xd.plan_rows = f64::from(inp[at + 12] as u32);
        at += 13;
        for k in 0..xd.nkeys.max(0) as usize {
            xd.fatt[k] = inp[at];
            xd.ftype[k] = inp[at + 1] as u32;
            xd.ktype[k] = inp[at + 2] as u32;
            xd.kcol[k] = inp[at + 3] as i16;
            xd.fsrc[k] = inp[at + 4];
            xd.fdim[k] = inp[at + 5];
            xd.fslot[k] = inp[at + 6];
            xd.kvarno[k] = inp[at + 7] as u32;
            xd.kx[k] = inp[at + 8];
            xd.kres[k] = inp[at + 9];
            at += 10;
        }
        xd.npay = inp[at];
        at += 1;
        for c in 0..xd.npay.max(0) as usize {
            xd.pcol[c] = inp[at] as i16;
            xd.ptype[c] = inp[at + 1] as u32;
            xd.pvarno[c] = inp[at + 2] as u32;
            xd.pres[c] = inp[at + 3];
            at += 4;
        }
    }
    *nrcol_out = take_run(inp, &mut at, rcols, unpack_col);
    tail_out.copy_from_slice(&inp[at..at + 17]);
    at += 17;
    series_out.lo = inp[at];
    series_out.hi = inp[at + 1];
    at += 2;
    series_out.step = take_i64(inp, &mut at);
    series_out.typid = inp[at] as u32;
    series_out.left = inp[at + 1] != 0;
    at += 2;
    unpack_elem(inp, &mut at, elem_out);
    let nstreams = tail_out[2].max(0) as usize;
    for st in streams_out.iter_mut().take(nstreams) {
        unpack_elem(inp, &mut at, st);
    }
    let ntests = tail_out[3].max(0) as usize;
    for xt in tests_out.iter_mut().take(ntests) {
        *xt = SpecXTest {
            need: inp[at],
            nullable: inp[at + 1] != 0,
            stream: inp[at + 2],
            doc_leaf: inp[at + 3],
            ncmps: inp[at + 4],
            joined: inp[at + 5] != 0,
            dim: inp[at + 6],
            ndims: inp[at + 7],
            stage: inp[at + 8],
            cmp: [SpecXCmp::default(); XCMPS],
        };
        at += 9;
        for c in 0..xt.ncmps.max(0) as usize {
            xt.cmp[c] = SpecXCmp {
                op: inp[at],
                elem: inp[at + 1],
                outer: inp[at + 2],
                outer_type: inp[at + 3] as u32,
                group: inp[at + 4],
            };
            at += 5;
        }
    }
}

#[derive(Debug)]
pub struct PackSpecCoreIntsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub relid: u32,
    pub is_table: bool,
    pub keys: &'a0 [SpecCol],
    pub aggs: &'a1 [SpecCall],
    pub set_masks: &'a2 [u32],
    pub funcs: &'a3 [SpecFunc],
    pub fcols: &'a4 [SpecCol],
    pub bins: &'a5 [SpecBin],
    pub part_index: &'a6 [u32],
    pub part_is_table: &'a7 [bool],
    pub tail: &'a8 [i32; 11],
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub dtail: &'a9 [i32; 7],
}
/// Packs `SiftAggSpec`'s core integer stream (up to `sift_agg_derive_pack`).
pub fn pack_spec_core_ints(
    PackSpecCoreIntsArgs {
        relid,
        is_table,
        keys,
        aggs,
        set_masks,
        funcs,
        fcols,
        bins,
        part_index,
        part_is_table,
        tail,
        tid_lo,
        tid_hi,
        dtail,
    }: PackSpecCoreIntsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Vec<i32> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&[
        relid as i32,
        keys.len() as i32,
        aggs.len() as i32,
        i32::from(is_table),
    ]);
    for k in keys {
        pack_col(k, &mut out);
    }
    for a in aggs {
        out.extend_from_slice(&[a.kind, a.restype as i32, a.nxcols]);
        pack_col(&a.arg, &mut out);
        pack_col(&a.arg2, &mut out);
        out.push(a.fclause);
        out.push(i32::from(a.dist_fuse_key));
        for c in 0..a.nxcols.max(0) as usize {
            pack_col(&a.xcol[c], &mut out);
        }
    }
    out.push(set_masks.len() as i32);
    for &m in set_masks {
        out.push(m as i32);
    }
    out.push(funcs.len() as i32);
    for f in funcs {
        out.push(f.nargs);
        for i in 0..f.nargs.max(0) as usize {
            out.push(f.key[i]);
        }
    }
    out.push(fcols.len() as i32);
    for fc in fcols {
        pack_col(fc, &mut out);
    }
    out.push(bins.len() as i32);
    for b in bins {
        pack_bin(b, &mut out);
    }
    out.push(part_index.len() as i32);
    for i in 0..part_index.len() {
        out.push(part_index[i] as i32);
        out.push(i32::from(part_is_table[i]));
    }
    out.extend_from_slice(tail);
    push_i64(&mut out, tid_lo as i64);
    push_i64(&mut out, tid_hi as i64);
    out.extend_from_slice(dtail);
    out
}

/// Scans `inp` to compute dynamic array counts before allocating in PG `MemoryContext`.
pub fn spec_unpack_counts(inp: &[i32]) -> (i32, i32, i32, i32, i32) {
    let nkeys = inp[1];
    let naggs = inp[2];
    let mut at = 4 + (nkeys.max(0) as usize) * 11;
    for _ in 0..naggs.max(0) {
        let nx = inp[at + 2].max(0) as usize;
        at += 3 + 22 + 2 + nx * 11;
    }
    let nsets = inp[at];
    at += 1 + nsets.max(0) as usize;
    let nfuncs = inp[at];
    at += 1;
    for _ in 0..nfuncs.max(0) {
        let na = inp[at].max(0) as usize;
        at += 1 + na;
    }
    let nfcols = inp[at];
    at += 1 + (nfcols.max(0) as usize) * 11;
    let nbins = inp[at];
    at += 1 + (nbins.max(0) as usize) * 8;
    let nparts = inp[at];
    (nkeys, naggs, nsets, nfuncs, nparts)
}

#[derive(Debug)]
pub struct UnpackSpecCoreIntsArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    'a10,
    'a11,
    'a12,
    'a13,
    'a14,
> {
    pub inp: &'a0 [i32],
    pub keys: &'a1 mut [SpecCol],
    pub aggs: &'a2 mut [SpecCall],
    pub set_masks: &'a3 mut [u32],
    pub funcs: &'a4 mut [SpecFunc],
    pub fcols: &'a5 mut [SpecCol],
    pub nfcols_out: &'a6 mut i32,
    pub bins: &'a7 mut [SpecBin],
    pub nbins_out: &'a8 mut i32,
    pub part_index: &'a9 mut [u32],
    pub part_is_table: &'a10 mut [bool],
    pub tail_out: &'a11 mut [i32; 11],
    pub tid_lo_out: &'a12 mut u64,
    pub tid_hi_out: &'a13 mut u64,
    pub dtail_out: &'a14 mut [i32; 7],
}
/// Unpacks `SiftAggSpec`'s core integer stream and returns the next `at` offset for `sift_agg_derive_unpack`.
pub fn unpack_spec_core_ints(
    UnpackSpecCoreIntsArgs {
        inp,
        keys,
        aggs,
        set_masks,
        funcs,
        fcols,
        nfcols_out,
        bins,
        nbins_out,
        part_index,
        part_is_table,
        tail_out,
        tid_lo_out,
        tid_hi_out,
        dtail_out,
    }: UnpackSpecCoreIntsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> usize {
    let mut at = 4usize;
    for k in keys.iter_mut() {
        *k = unpack_col(inp, &mut at);
    }
    for a in aggs.iter_mut() {
        a.kind = inp[at];
        a.restype = inp[at + 1] as u32;
        a.nxcols = inp[at + 2];
        at += 3;
        a.arg = unpack_col(inp, &mut at);
        a.arg2 = unpack_col(inp, &mut at);
        a.fclause = inp[at];
        a.dist_fuse_key = inp[at + 1] as i16;
        at += 2;
        for c in 0..a.nxcols.max(0) as usize {
            a.xcol[c] = unpack_col(inp, &mut at);
        }
    }
    take_run(inp, &mut at, set_masks, |inp, at| {
        *at += 1;
        inp[*at - 1] as u32
    });
    let nfuncs = inp[at].max(0) as usize;
    at += 1;
    for f in funcs.iter_mut().take(nfuncs) {
        f.nargs = inp[at];
        at += 1;
        for i in 0..f.nargs.max(0) as usize {
            f.key[i] = inp[at];
            at += 1;
        }
    }
    *nfcols_out = take_run(inp, &mut at, fcols, unpack_col);
    *nbins_out = take_run(inp, &mut at, bins, unpack_bin);
    let nparts = inp[at].max(0) as usize;
    at += 1;
    for k in 0..nparts {
        part_index[k] = inp[at] as u32;
        part_is_table[k] = inp[at + 1] != 0;
        at += 2;
    }
    tail_out.copy_from_slice(&inp[at..at + 11]);
    at += 11;
    *tid_lo_out = take_i64(inp, &mut at) as u64;
    *tid_hi_out = take_i64(inp, &mut at) as u64;
    dtail_out.copy_from_slice(&inp[at..at + 7]);
    at + 7
}
