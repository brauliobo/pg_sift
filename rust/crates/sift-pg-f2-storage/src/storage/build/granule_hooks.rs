use crate::f2::storage::abi::base::{
    CColPred, SIFT_CELL_INT, SIFT_CELL_STR, sift_f2d_part_read_sec_try, sift_f2d_part_section,
};
use crate::f2::storage::abi::consts::SEC_KEY_MARKS;
use crate::f2::storage::abi::granule::CChunkRef;
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::l0::uniq::bloom::{Block, blocks_for, put_tag, tag};
use crate::f2::storage::l0::uniq::sift_fmix64;
use crate::f2::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::meta::stats::{
    SiftColStatsC, predicate_prior, sift_col_stats_bytes_per_row, sift_col_stats_get, sift_col_stats_granule,
    sift_col_stats_nulls, sift_col_stats_pass_prior,
};
use crate::f2::storage::part::marks::CKeySpec;
use crate::host::SiftConjunctInit;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::hash::SIFT_FIB64;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx, PgSlice};
use sift_vec::adapt::{CostClass, cost_class_ns};
const SIFT_LF_COLD_LEVEL: u8 = 2;
const SIFT_LF_EXT_REMOTE: u8 = 1 << 0;
use crate::f2::consts::SIFT_UNIQ_BLOOM_PROBES;
use crate::f2::storage::abi::consts::{SIFT_PARTHDR_VERSION_2_3, SIFT_UNIQ_FILTER_MAGIC, SIFT_UNIQ_FILTER_VERSION};
const SIFT_UNIQ_BLOOM_BPK: u32 = 8;
use crate::f2::consts::SIFT_UNIQ_BLOOM_BLOCK_BYTES;
use crate::f2::storage::abi::consts::SIFT_UNIQ_BLOOM_BLOCK_BITS;
const SIFT_UNIQ_FILTER_MAX_ROWS: u64 = 1_048_576;
use crate::storage::root::stor::UniqFilterPgInfo;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CUniqFilterHdr {
    pub magic: u32,
    pub version: u16,
    pub nprobes: u8,
    pub flags: u8,
    pub nblocks: u32,
    pub nkeys: u32,
}
#[derive(Debug)]
pub struct UniqFilterBuild<'a> {
    info: UniqFilterPgInfo,
    scratch: Option<PgMemCtx<'a>>,
    aborted: bool,
    nblocks: u32,
    nkeys: u32,
    max_keys: u32,
    buf: PgSlice<'a, u8>,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CColValueFull {
    v_bits: u64,
    len: u32,
    _pad0: u32,
    lo: i64,
    isnull: bool,
    overflow: bool,
    _pad1: [u8; 6],
    xp: *const c_char,
    xplen: u32,
    tag: u8,
    _pad2: [u8; 3],
}
sift_pg_base::from_zeros!(CColValueFull);
const _: () = assert!(core::mem::size_of::<CColValueFull>() == 48);
use crate::f2::storage::root::stor::{sift_f2d_uniq_filter_pg_hash_try, sift_f2d_uniq_filter_pg_init_try};
/* ---- Marks hooks ---- */
/// The key marks of a part, which live as long as the part.
pub unsafe fn sift_f2d_part_key_marks_load_try<'p>(
    rel: &HostRel,
    part: &'p sift_pg_col::host::types::CSiftPart,
    spec: &CKeySpec,
) -> Result<Option<&'p HeldKeyMarks>, SiftError> {
    unsafe {
        if !part.key_marks_read.get() {
            if sift_f2d_part_section(part, SEC_KEY_MARKS).is_null() {
                part.key_marks_read.set(true);
                return Ok(None);
            }
            let memory =
                McxtRef::from_raw(sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(ptr::from_ref(part).cast()));
            let section = memory.switch(|| {
                sift_f2d_part_read_sec_try(sift_pg_col::host::types::PartReader::borrow(&*rel, part)?, SEC_KEY_MARKS)
            })?;
            let len = section.as_ref().map_or(0, |bytes| bytes.len() as u64);
            let blob = section.map_or(core::ptr::null_mut::<core::ffi::c_void>(), |bytes| bytes.into_raw().cast());
            let marks = HeldKeyMarks::open(
                sift_pg_base::guard::opt_slice(blob.cast(), len as usize),
                &*ptr::from_ref(spec).cast(),
                part.hdr().ngranules,
            )
            .map_err(|error| SiftError::corrupt_index(format!("{}.", error.damage_text())))?;
            part.key_marks.set(ptr::from_mut(memory.alloc(marks)?).cast());
            part.key_marks_read.set(true);
        }
        Ok(part.key_marks.get().cast::<HeldKeyMarks>().as_ref())
    }
}
#[inline]
pub fn sift_f2d_col_stats_granule(
    b: Option<&mut crate::storage::meta::stats::SiftColStatsBuilder>,
    c: c_int,
    nrows: c_int,
    nnull: u32,
    r: &CChunkRef,
) {
    let cls = crate::f2::manifest::core_walk_meta::sift_rs_f2_codec_class(r.enc) as u8;
    sift_col_stats_granule(b, c, nrows as u32, nnull, r.len, r.enc, cls);
}
/// The cost of a test on a chunk of encoding `enc`, before it is measured.
const fn cost_class(enc: u16) -> CostClass {
    match enc {
        9 | 4 | 24 => CostClass::Const,
        10 => CostClass::BoolBits,
        15 => CostClass::Rle,
        5 | 2 => CostClass::DictBitset,
        3 => CostClass::Delta,
        21 => CostClass::Fsst,
        6 | 22 | 18 | 26 => CostClass::StrBlock,
        _ => CostClass::Num64,
    }
}
pub unsafe fn sift_f2d_seed_filter_apply_try(
    rel: &HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    d: *const CSiftPartDesc,
    preds: *const CColPred,
    npreds: c_int,
    af: *mut SiftAdaptiveFilter,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dr = &*d.cast::<CSiftPartDesc>();
        let order = &mut *af;
        order.set_io_cold(dr.level >= SIFT_LF_COLD_LEVEL || (dr.ext_flags & SIFT_LF_EXT_REMOTE) != 0);
        if order.granules_seen() != 0 || npreds <= 0 {
            return Ok(());
        }
        let mut cs: SiftColStatsC = sift_pg_base::zero::FromZeros::new_zeroed();
        let ok = crate::f2::storage::part::marks::sift_rs_part_col_stats(rel, &*part, &mut cs)?;

        if !ok {
            return Ok(());
        }
        {
            let part_nrows = (*part).hdr().nrows;
            let mut init = Vec::with_capacity(npreds as usize);
            for (k, pk) in sift_pg_base::guard::opt_slice(preds, npreds.max(0) as usize).iter().enumerate() {
                let st_k = &order.states()[k];
                let pst = sift_col_stats_get(&cs, pk.col);
                let nulls = sift_col_stats_nulls(&cs, pk.col);
                let pass_prior = sift_col_stats_pass_prior(&pst, part_nrows, nulls, predicate_prior(pk.op).0, pk.nvals);
                let cpu = st_k.cpu.max(cost_class_ns(cost_class(pst.dominant_enc)));
                let io = sift_col_stats_bytes_per_row(&pst, part_nrows);
                init.push(SiftConjunctInit {
                    col: pk.col,
                    barrier_group: st_k.barrier_group,
                    pass_prior,
                    cpu_ns_row: cpu,
                    io_bytes_row: io,
                });
            }
            order.reset(&init, order.io_cold());
            Ok(())
        }
    }
}
/* ---- Uniq bloom filter hooks ---- */
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CColInFull {
    kind: i32,
    _pad0: u32,
    i: *const i64,
    f: *const f64,
    s: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
    hint: u8,
    _pad1: u8,
    scale: i8,
    _pad2: u8,
    group1: u16,
    _pad3: u16,
    eoff: *const u32,
    xpay: *const *const c_char,
    xplen: *const u32,
    dcode: *const u32,
    pdict: *const crate::f2::storage::abi::base::CDictEnc,
    astext: bool,
    _tail: [u8; 15],
}
fn w5_extract_cell(
    col: &CColInFull,
    r: usize,
    allow_num_exc: bool,
    out: &mut CColValueFull,
    isnull_out: &mut bool,
) -> bool {
    unsafe {
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        let tag = if !col.tag.is_null() { *col.tag.add(r) } else { 0 };
        if tag != 0 {
            if allow_num_exc && !col.xpay.is_null() && !col.xplen.is_null() {
                let xplen = *col.xplen.add(r);
                if xplen > 0 {
                    out.isnull = true;
                    out.xp = *col.xpay.add(r);
                    out.xplen = xplen;
                    *isnull_out = false;
                    return true;
                }
            }
            return false;
        }
        if col.kind == SIFT_CELL_INT as i32 {
            let nl = !col.isnull.is_null() && *col.isnull.add(r);
            *isnull_out = nl;
            if !nl {
                out.v_bits = (*col.i.add(r)) as u64;
            }
            return true;
        }
        if col.kind == SIFT_CELL_STR as i32 {
            if !col.dcode.is_null() && !col.pdict.is_null() {
                let code = *col.dcode.add(r);
                if code == 0 {
                    *isnull_out = true;
                    return true;
                }
                let pd = &*col.pdict;
                if code > pd.n {
                    return false;
                }
                *isnull_out = false;
                let idx = (code - 1) as usize;
                out.v_bits = (*pd.p.add(idx)) as usize as u64;
                out.len = *pd.len.add(idx);
                return true;
            }
            if !col.isnull.is_null() && *col.isnull.add(r) {
                *isnull_out = true;
                return true;
            }
            *isnull_out = false;
            out.v_bits = (*col.s.add(r)) as usize as u64;
            out.len = *col.slen.add(r);
            return true;
        }
        false
    }
}
impl<'a> UniqFilterBuild<'a> {
    pub(crate) unsafe fn begin(
        rel: Option<&HostRel>,
        est_rows: u64,
        cx: McxtRef<'a>,
    ) -> Result<Option<Box<Self>>, SiftError> {
        unsafe {
            let Some(rel) = rel else { return Ok(None) };
            if est_rows == 0 || est_rows > SIFT_UNIQ_FILTER_MAX_ROWS {
                return Ok(None);
            }
            let ver = crate::f2::storage::part::base::format_exports::sift_r3_part_write_version(Some(rel), 0)?;
            if ver < SIFT_PARTHDR_VERSION_2_3 {
                return Ok(None);
            }
            let mut info: UniqFilterPgInfo = sift_pg_base::zero::FromZeros::new_zeroed();
            if !sift_f2d_uniq_filter_pg_init_try(rel, Some(cx), &mut info)? {
                return Ok(None);
            }
            let nblocks = blocks_for(est_rows as u32, SIFT_UNIQ_BLOOM_BPK) as u32;
            let max_keys = SIFT_UNIQ_FILTER_MAX_ROWS
                .min((nblocks as u64) * SIFT_UNIQ_BLOOM_BLOCK_BITS / (SIFT_UNIQ_BLOOM_BPK as u64) + 64)
                as u32;
            let total_bytes =
                core::mem::size_of::<CUniqFilterHdr>() + (nblocks as usize) * (SIFT_UNIQ_BLOOM_BLOCK_BYTES as usize);

            let buf = cx.zeroed_slice::<u8>(total_bytes)?;
            let scratch = if info.need_scratch {
                Some(crate::storage::abi::base::sift_f2d_mcxt_create(Some(cx), c"sift uniq filter scratch")?)
            } else {
                None
            };
            Ok(Some(Box::new(Self { info, scratch, aborted: false, nblocks, nkeys: 0, max_keys, buf })))
        }
    }
    pub(crate) unsafe fn add_cols(&mut self, cols: &[CColInFull], nrows: u32) -> Result<(), SiftError> {
        unsafe {
            if self.aborted {
                return Ok(());
            }
            let payload = &mut self.buf[core::mem::size_of::<CUniqFilterHdr>()..];
            let ([], blocks, []) = payload.align_to_mut::<Block>() else {
                return Err(SiftError::invariant("misaligned unique filter blocks"));
            };
            for r in 0..nrows as usize {
                let mut fp64 = SIFT_FIB64;
                let mut has_null = false;
                let mut ok = true;
                for k in 0..self.info.nkey_cols as usize {
                    let c = self.info.leaf[k];
                    let lanes = self.info.lanes[k];
                    let mut v = [<CColValueFull as sift_pg_base::zero::FromZeros>::new_zeroed(); 2];
                    let mut nl = false;
                    let mut h64 = 0u64;
                    if c + lanes > cols.len() as i32
                        || !w5_extract_cell(&cols[c as usize], r, self.info.is_numeric[k], &mut v[0], &mut nl)
                    {
                        ok = false;
                        break;
                    }
                    if !nl && lanes == 2 {
                        let mut l1n = false;
                        if !w5_extract_cell(&cols[(c + 1) as usize], r, false, &mut v[1], &mut l1n)
                            || (l1n && !v[0].isnull)
                        {
                            ok = false;
                            break;
                        }
                    }
                    if nl {
                        has_null = true;
                    } else {
                        h64 = sift_f2d_uniq_filter_pg_hash_try(
                            &*self.info.pg_ctx,
                            k as c_int,
                            &v,
                            self.scratch.as_ref().map(PgMemCtx::mcxt),
                        )?;
                    }
                    let mix = h64.wrapping_add(SIFT_FIB64).wrapping_add(fp64 << 6).wrapping_add(fp64 >> 2);
                    fp64 = sift_fmix64(fp64 ^ mix);
                }
                if !ok {
                    self.aborted = true;
                    break;
                }
                if !(has_null && !self.info.nulls_not_distinct) {
                    if self.nkeys >= self.max_keys {
                        self.aborted = true;
                        break;
                    }
                    put_tag(blocks, tag(fp64));
                    self.nkeys += 1;
                }

                if (r + 1) % 256 == 0
                    && let Some(cx) = &mut self.scratch
                {
                    cx.reset()?;
                }
            }
            if let Some(cx) = &mut self.scratch {
                cx.reset()?;
            }
            Ok(())
        }
    }
    pub(crate) fn finish(mut self) -> Option<PgSlice<'a, u8>> {
        if self.aborted {
            return None;
        }
        let hdr = CUniqFilterHdr {
            magic: SIFT_UNIQ_FILTER_MAGIC,
            version: SIFT_UNIQ_FILTER_VERSION,
            nprobes: SIFT_UNIQ_BLOOM_PROBES as u8,
            flags: 0,
            nblocks: self.nblocks,
            nkeys: self.nkeys,
        };

        unsafe {
            ptr::write_unaligned(self.buf.as_mut_ptr().cast::<CUniqFilterHdr>(), hdr);
        }
        Some(self.buf)
    }
}
