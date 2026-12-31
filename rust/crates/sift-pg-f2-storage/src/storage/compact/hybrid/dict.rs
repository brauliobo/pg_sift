use crate::f2::storage::abi::base::{CDictEnc, CPartBuf, SIFT_CELL_INT, SIFT_CELL_STR, sift_f2d_part_buf_append_try};
use crate::f2::storage::abi::consts::SIFT_PAG_ENUM_SLOTS;
use crate::f2::storage::abi::structs::{CSiftHybridOutGran, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::common::{corrupt_err, invalid_err};
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::runner::hybrid::dict_api::hyb_adopt_codecs;
use crate::f2::storage::compact::runner::hybrid::point_api::{hyb_point_col_collect_try, hyb_point_col_put_try};
use crate::f2::storage::granule::part::read::{StrDict, part_str_dict};
use crate::f2::storage::part::base::api::open_part;
use crate::f2::storage::part::point_dir::{CPointCol, CPointDir};
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::guard::opt_slice;
use crate::host::SiftPreaggSketchSpec;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::dict::{CodeMap, SourceCodeMaps};
use sift_f2_compact::epoch::EpochTable;
use sift_f2_compact::hybrid_codecs::{UnionDictOutcome, build_union_str_dict};
use sift_f2_compact::hybrid_emit::{ExcRaw, point_leaf_has_exception};
use sift_f2_compact::hybrid_ops::{assemble_point_dir_wire, cubes_read_str_codes};
use sift_f2_part::point_dir::{SIFT_POINT_MAX_COLS, SIFT_POINT_MAX_COMP, SIFT_POINT_MIN_ROWS, SIFT_POINT_ROW_BITS};
use sift_f2_preagg::wire::{SIFT_PCUBE_ELEM_ENUM, SIFT_PREAGG_MAX_SKETCHES};
use sift_host::SiftError;
use sift_pg_col::host::types::CPartCodecs;
/// The rewritten rows of one epoch.
#[derive(Debug)]
pub struct HybridEpoch {
    /// Null until a row of a rewritten granule falls in the epoch.
    pub rows: *mut CSiftRowBuf,
    pub cross_granule: bool,
}
impl Default for HybridEpoch {
    fn default() -> Self {
        Self { rows: ptr::null_mut(), cross_granule: false }
    }
}
pub type HybridEpochs = EpochTable<HybridEpoch>;
/// The string dictionaries of a part that a hybrid compaction writes.
#[derive(Debug, Default)]
pub struct HybridDicts {
    /// The source part with the most rows; its compression tables are taken over.
    pub dominant: c_int,
    union: Vec<Option<UnionDict>>,
    encs: Vec<*const CDictEnc>,
    maps: SourceCodeMaps,
    adopted: Vec<Option<AdoptedDict>>,
    pub codecs: *mut CPartCodecs,
}

/// A sorted dictionary over the strings of every source part; `enc` points into the other fields.
#[derive(Debug)]
struct UnionDict {
    _arena: Vec<u8>,
    _strings: Vec<*const c_char>,
    _lens: Vec<u32>,
    enc: CDictEnc,
}

/// A trained compression table as the dominant part stores it.
#[derive(Debug)]
pub(crate) struct AdoptedDict {
    pub raw: Vec<u8>,
    pub zstd: bool,
}

impl UnionDict {
    fn new(arena: Vec<u8>, offsets: &[u32], lens: Vec<u32>) -> Self {
        let strings: Vec<*const c_char> = offsets.iter().map(|&off| arena[off as usize..].as_ptr().cast()).collect();
        let enc = CDictEnc {
            n: lens.len() as u32,
            _pad: 0,
            p: strings.as_ptr(),
            len: lens.as_ptr(),
            row_codes: ptr::null(),
            _tail: ptr::null(),
        };
        Self { _arena: arena, _strings: strings, _lens: lens, enc }
    }
}

impl HybridDicts {
    /// The dictionary of each column for the encoders, null where there is none; empty before the plan is built.
    pub fn encoders(&self) -> &[*const CDictEnc] {
        &self.encs
    }

    pub(crate) fn encoder(&self, col: usize) -> Option<&CDictEnc> {
        self.union[col].as_ref().map(|d| &d.enc)
    }

    /// The code maps of the source parts whose granules are copied.
    pub(crate) fn source(&self, source: usize) -> &[Option<CodeMap>] {
        self.maps.source(source)
    }

    /// Strings in the dictionary of each column.
    pub(crate) fn lens(&self) -> Vec<Option<u32>> {
        self.union.iter().map(|d| d.as_ref().map(|d| d.enc.n)).collect()
    }

    pub(crate) fn maps(&self) -> &SourceCodeMaps {
        &self.maps
    }

    pub(crate) fn ncols(&self) -> usize {
        self.union.len()
    }

    pub(crate) fn adopted(&self, col: usize) -> Option<&AdoptedDict> {
        self.adopted.get(col)?.as_ref()
    }

    pub(crate) fn adopt(&mut self, col: usize, dict: AdoptedDict) {
        self.adopted[col] = Some(dict);
    }

    /// The code that `code` of column `col` of a source part has in the written part.
    pub(crate) fn union_code(&self, source: usize, col: usize, code: u64) -> Result<u32, SiftError> {
        let codes = self.source(source)[col].as_ref().map_or(&[][..], |map| &map.codes);
        codes.get(code as usize).copied().ok_or_else(|| {
            corrupt_err(format!("A dictionary code {code} is past the {} strings of its dictionary.", codes.len()))
        })
    }
}
use crate::f2::storage::build::delta_hooks::sift_f2d_rowbuf_values;
use crate::f2::storage::build::pruning_hooks::sift_f2d_part_dict_max;

/// The strings of column `c` in the rewritten rows; `None` when one is too long for a dictionary that has to have it.
///
/// # Safety
/// The row buffer of every epoch is null or live.
unsafe fn rewritten_strings(epochs: &HybridEpochs, c: usize, need_codes: bool) -> Option<Vec<&[u8]>> {
    let mut out: Vec<&[u8]> = Vec::new();
    // SAFETY: a row buffer is null or has its strings, their lengths and null flags for each value of the column.
    for rb in epochs.values().filter_map(|e| unsafe { e.rows.as_ref() }) {
        let (nulls, strings, lens) = unsafe {
            let nv = sift_f2d_rowbuf_values(rb, c as c_int) as usize;
            (
                opt_slice((*rb.isnull.add(c)).cast_const(), nv),
                opt_slice((*rb.s.add(c)).cast_const(), nv),
                opt_slice((*rb.slen.add(c)).cast_const(), nv),
            )
        };
        for ((&s, &len), _) in strings.iter().zip(lens).zip(nulls).filter(|&(_, &null)| !null) {
            if len <= 1024 {
                out.push(unsafe { opt_slice(s.cast::<u8>(), len as usize) });
            } else if need_codes {
                return None;
            }
        }
    }
    Some(out)
}

impl HybridDicts {
    /// Builds the dictionary of column `c`; false when the compaction cannot copy granules without one.
    ///
    /// # Safety
    /// As for `rewritten_strings`.
    unsafe fn add_union(
        &mut self,
        loaded: &[Option<StrDict<'_>>],
        c: usize,
        epochs: &HybridEpochs,
        est_nn: u64,
        need_pass_dict: bool,
        need_codes: bool,
        has_pass: &[bool],
    ) -> Result<bool, SiftError> {
        let inputs: Vec<Option<Vec<&[u8]>>> = loaded.iter().map(|d| d.map(|d| d.iter().collect())).collect();
        let Some(rewritten) = (unsafe { rewritten_strings(epochs, c, need_codes) }) else {
            return Ok(false);
        };
        let dmax = sift_f2d_part_dict_max(est_nn.max(1).min(u64::from(u32::MAX)) as u32);
        match build_union_str_dict(&inputs, &rewritten, has_pass, dmax as usize, need_pass_dict, need_codes) {
            Err(_) => Err(corrupt_err("The strings of a dictionary are not in ascending order.")),
            Ok(UnionDictOutcome::Reject) => Ok(false),
            Ok(UnionDictOutcome::Skip) => Ok(true),
            Ok(UnionDictOutcome::Built { arena, offsets, lens, part_maps }) => {
                self.union[c] = Some(UnionDict::new(arena, &offsets, lens));
                for (p, map) in part_maps.into_iter().enumerate() {
                    if let Some((codes, identity)) = map {
                        self.maps.set(p, c, CodeMap { codes, identity });
                    }
                }
                Ok(true)
            }
        }
    }
}
fn preagg_cubes_need_col(
    cubes: &[SiftPreaggCubeDesc],
    sketches: &[[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]],
    col: u16,
) -> bool {
    let ncubes = cubes.len();
    let mut flags = Vec::with_capacity(ncubes);
    let mut enum_leaves = Vec::with_capacity(ncubes);
    let mut dims_own: Vec<Vec<(u16, u8)>> = Vec::with_capacity(ncubes);
    let mut dists_own: Vec<Vec<u16>> = Vec::with_capacity(ncubes);
    let mut sks_own: Vec<Vec<(u16, u16)>> = Vec::with_capacity(ncubes);
    for (cd, sks) in cubes.iter().zip(sketches) {
        flags.push(cd.flags);
        enum_leaves.push(cd.enum_leaf);
        let nd = usize::from(cd.ndims).min(16);
        dims_own.push((0..nd).map(|d| (cd.dim_leaf[d], cd.dim_kind[d])).collect());
        let ndist = usize::from(cd.ndistinct).min(8);
        dists_own.push(cd.dist_leaf[..ndist].to_vec());
        let nsk = usize::from(cd.nsketches).min(SIFT_PREAGG_MAX_SKETCHES);
        sks_own.push(sks[..nsk].iter().map(|s| (s.leaf, s.kind)).collect());
    }
    let dims_r: Vec<&[(u16, u8)]> = dims_own.iter().map(Vec::as_slice).collect();
    let dists_r: Vec<&[u16]> = dists_own.iter().map(Vec::as_slice).collect();
    let sks_r: Vec<&[(u16, u16)]> = sks_own.iter().map(Vec::as_slice).collect();
    cubes_read_str_codes(&flags, &enum_leaves, &dims_r, &dists_r, &sks_r, col)
}

pub(crate) unsafe fn sift_rs_hyb_build_dict_plan_full(
    rel: &HostRel,
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    spec: *const CSiftPartSpec,
    dicts: &mut HybridDicts,
    epochs: &HybridEpochs,
    dom_has_pass: bool,
    php: &[bool],
    has_preagg: bool,
    pa_cubes: *const SiftPreaggCubeDesc,
    pa_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    pa_ncubes: c_int,
    der_cubes: *const SiftPreaggCubeDesc,
    der_sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    der_ncubes: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let sp = &*spec;
        let nc = sp.ncols.max(0) as usize;
        let np = ngens.max(0) as usize;
        let (kinds, cins) = (opt_slice(sp.kinds, nc), opt_slice(in_parts, np));
        dicts.union = (0..nc).map(|_| None).collect();
        dicts.adopted = (0..nc).map(|_| None).collect();
        dicts.maps = SourceCodeMaps::new(np, nc);
        let dom = dicts.dominant as usize;
        let total_rows: u64 = cins.iter().map(|h| h.d.nrows).sum();
        let any_part_has_pass = dom_has_pass || php.iter().any(|&b| b);
        let pa_nc = if has_preagg { pa_ncubes.max(0) as usize } else { 0 };
        let der_nc = der_ncubes.max(0) as usize;
        let (pa_cubes, pa_sketches) = (opt_slice(pa_cubes, pa_nc), opt_slice(pa_sketches, pa_nc));
        let (der_cubes, der_sketches) = (opt_slice(der_cubes, der_nc), opt_slice(der_sketches, der_nc));
        for (c, &kind) in kinds.iter().enumerate() {
            if kind != (SIFT_CELL_STR as i32) {
                continue;
            }
            let need_codes = preagg_cubes_need_col(pa_cubes, pa_sketches, c as u16)
                || preagg_cubes_need_col(der_cubes, der_sketches, c as u16);
            let dom_dict = part_str_dict(rel, open_part(cins[dom].part)?, c as c_int)?;
            if dom_dict.is_none() && any_part_has_pass {
                if need_codes {
                    return Ok(false);
                }
                continue;
            }
            let mut loaded = Vec::with_capacity(np);
            for (p, hin) in cins.iter().enumerate() {
                loaded.push(if p == dom { dom_dict } else { part_str_dict(rel, open_part(hin.part)?, c as c_int)? });
            }
            let need_pass = need_codes || loaded.iter().zip(php).any(|(d, &pass)| pass && d.is_some());
            if !dicts.add_union(&loaded, c, epochs, total_rows, need_pass, need_codes, php)? {
                return Ok(false);
            }
        }
        let too_many = |d: &CDictEnc| d.n > SIFT_PAG_ENUM_SLOTS;
        let mut enums = pa_cubes.iter().filter(|cd| (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0);
        if enums.any(|cd| dicts.encoder(usize::from(cd.enum_leaf)).is_none_or(too_many)) {
            return Ok(false);
        }
        let dom_rows = cins[dom].d.nrows;
        if dom_rows.saturating_mul(4) >= total_rows || dom_rows >= 500_000 || any_part_has_pass {
            hyb_adopt_codecs(rel, cins[dom].part, dicts)?;
        }
        dicts.encs = dicts.union.iter().map(|d| d.as_ref().map_or(ptr::null(), |d| &raw const d.enc)).collect();
        Ok(true)
    }
}

pub(crate) unsafe fn sift_rs_hyb_rebuild_point_dir_full(
    hx_opaque: *const c_void,
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    spec: *const CSiftPartSpec,
    pd: *const CPointDir,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    nrows: u64,
    part_bytes: u64,
    rew_dicts: *mut c_void,
    pcx: *mut sift_abi::HostMemCtx,
    body: *mut c_void,
    body_data: *const *const u8,
    body_len: &c_int,
    out_buf: *mut CPartBuf,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if spec.is_null() || pd.is_null() || out_buf.is_null() || ok_out.is_null() {
            return Err(invalid_err("null rebuild_point_dir_full arg"));
        }
        *ok_out = false;
        if nrows < SIFT_POINT_MIN_ROWS as u64
            || nrows > u64::from(u32::MAX)
            || ng == 0
            || u64::from(ng) > (1u64 << (32 - SIFT_POINT_ROW_BITS))
        {
            return Ok(());
        }
        let sp = &*spec;
        let nc = sp.ncols.max(0) as usize;
        let (kinds, pdr, cins, cgrs) =
            (opt_slice(sp.kinds, nc), &*pd, opt_slice(in_parts, ngens.max(0) as usize), opt_slice(grans, ng as usize));
        let in_excs: Vec<&[ExcRaw]> = cins.iter().map(|h| opt_slice(h.excs, h.nexcs.max(0) as usize)).collect();
        let out_excs: Vec<(bool, u16, u32, &[ExcRaw])> = cgrs
            .iter()
            .map(|og| {
                let ex = {
                    let ptr: *const ExcRaw = og.excs.cast();
                    opt_slice(ptr, og.nexcs.max(0) as usize)
                };
                (og.is_pass, og.src_part, og.src_g, ex)
            })
            .collect();
        let mut kept: Vec<[u8; 32]> = Vec::new();
        let mut spent = 8u64;
        let mut want = vec![false; nc.max(1)];
        let nr = nrows as usize;
        let mut raw_h = vec![0u64; nr];
        let mut raw_r = vec![0u32; nr];
        let pcols = usize::from(pdr.hdr.ncols).min(SIFT_POINT_MAX_COLS);
        for k in 0..pcols {
            if kept.len() >= SIFT_POINT_MAX_COLS {
                break;
            }
            let src = &pdr.cols[k];
            let nl = usize::from(src.nleaves);
            if nl == 0 || nl > SIFT_POINT_MAX_COMP {
                continue;
            }
            let valid = (0..nl).all(|i| {
                let leaf = usize::from(src.leaves[i]);
                leaf < nc
                    && (kinds[leaf] == (SIFT_CELL_INT as i32) || kinds[leaf] == (SIFT_CELL_STR as i32))
                    && !point_leaf_has_exception(&in_excs, &out_excs, leaf as u16)
            });
            if !valid {
                continue;
            }
            want.fill(false);
            for i in 0..nl {
                want[usize::from(src.leaves[i])] = true;
            }
            let mut nseen = 0u32;
            hyb_point_col_collect_try(
                hx_opaque.cast(),
                grans,
                ng,
                rew_dicts,
                pcx,
                src,
                want.as_mut_ptr(),
                raw_h.as_mut_ptr(),
                raw_r.as_mut_ptr(),
                &mut nseen,
            )?;
            if nseen > 0 && kept.len() < SIFT_POINT_MAX_COLS {
                let mut col_out = CPointCol::default();
                let mut col_kept = false;
                hyb_point_col_put_try(
                    raw_h.as_ptr(),
                    raw_r.as_ptr(),
                    nseen,
                    part_bytes,
                    &mut spent,
                    body,
                    src,
                    &mut col_out,
                    &mut col_kept,
                )?;
                if col_kept {
                    let mut raw_col = [0u8; 32];
                    sift_pg_base::guard::copy_opt(ptr::from_ref(&col_out).cast::<u8>(), raw_col.as_mut_ptr(), 32);
                    kept.push(raw_col);
                }
            }
        }
        if kept.is_empty() {
            return Ok(());
        }
        let (bd, bl) = (*body_data, (*body_len).max(0) as usize);
        let body_sl = opt_slice(bd, bl);
        let wire = assemble_point_dir_wire(&kept, body_sl);
        sift_f2d_part_buf_append_try(out_buf, wire.as_ptr(), wire.len() as u64)?;
        *ok_out = true;
        Ok(())
    }
}
