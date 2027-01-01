use crate::SiftTermInfo;
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_FST_MAGIC, SIFT_FST_VERSION, SIFT_SEC_DICT, SIFT_SEC_DICTIDX};
use crate::dispatch::io::pg_dict_max;
use crate::fst_api::{CSiftFstHeader, FstStream};
use crate::host::{ContextBox, pg_mcxt_current};
use crate::record::bytes_of;
use crate::runs::RunSpool;
use crate::seg_abi::{CSiftSegHeaderData, CSiftSpoolPool, seg_sw_tell, seg_sw_write};
use core::ptr::NonNull;
use sift_abi::handles::SiftSpoolArena;
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::dict::driver::{DictWriteHost, DictWriterState};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
const SIFT_DICT_BLOCK_MAX_BYTES: i64 = 65535;

#[derive(Debug)]
pub(crate) struct TermDictionaryWriter {
    state: ContextBox<DictWriterState>,
    output: DictionaryOutput,
}

#[derive(Debug)]
struct DictionaryOutput {
    entries: RunSpool,
    index: RunSpool,
    fst: Option<FstOutput>,
}

#[derive(Debug)]
enum FstOutput {
    Local(FstStream, RunSpool),
    External(RunSpool, u64),
}

impl DictWriteHost for DictionaryOutput {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.entries.write(bytes)
    }

    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.index.write(bytes)
    }

    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        if let Some(FstOutput::Local(builder, spool)) = &mut self.fst {
            builder.add(term, block_id, |chunk| spool.write(chunk))?;
        }
        Ok(())
    }
}

fn c_info_to_meta(info: &SiftTermInfo) -> DecodedTermMeta {
    DecodedTermMeta {
        df: info.df,
        post_off: info.post_off,
        post_len: info.post_len,
        codec_len: info.codec_len,
        nnib: info.nnib,
        pos_len: info.pos_len,
        inline_pos_off: None,
        inline_keys: info.inline_keys,
        inline_tf: info.inline_tf,
        flags: info.flags,
        max_bound: info.max_bound,
    }
}

#[inline]
pub(crate) fn dict_block_bytes_limit() -> u32 {
    unsafe { sift_host_limit_get(c"dict_block_bytes".as_ptr(), SIFT_DICT_BLOCK_MAX_BYTES) as u32 }
}
unsafe fn alloc_dict_spool(
    pool: &mut CSiftSpoolPool,
    arena: Option<NonNull<SiftSpoolArena>>,
) -> Result<RunSpool, SiftError> {
    unsafe {
        match arena {
            Some(arena) => RunSpool::in_arena(arena),
            None => RunSpool::pooled(pool),
        }
    }
}

impl TermDictionaryWriter {
    pub(crate) unsafe fn begin(
        sw: &CStreamWriter,
        packed: bool,
        pos2: bool,
        fmt64: bool,
        external: bool,
        pool: &mut CSiftSpoolPool,
        arena: Option<NonNull<SiftSpoolArena>>,
    ) -> Result<Self, SiftError> {
        unsafe {
            if external && !fmt64 {
                return Err(SiftError::invariant("sift: external FST requires a 64-bit dictionary"));
            }
            let fst = if fmt64 && !external {
                let spool = alloc_dict_spool(pool, arena)?;
                Some(FstOutput::Local(FstStream::new()?, spool))
            } else {
                None
            };
            let entries = alloc_dict_spool(pool, arena)?;
            let index = alloc_dict_spool(pool, arena)?;
            let state = DictWriterState::new(packed, pos2, fmt64, seg_sw_tell(sw));
            Ok(Self {
                state: ContextBox::new(pg_mcxt_current().as_ref(), state)?,
                output: DictionaryOutput { entries, index, fst },
            })
        }
    }
    pub(crate) fn adopt(&mut self, spool: RunSpool, estimate: u64) {
        self.output.fst = Some(FstOutput::External(spool, estimate));
    }
    pub(crate) unsafe fn add(&mut self, term: &[u8], info: &SiftTermInfo) -> Result<(), SiftError> {
        let positions = unsafe { crate::guard::opt_slice(info.inline_pos, info.pos_len as usize) };
        let limit = pg_dict_max(self.state.fmt64);
        self.state.add(&mut self.output, term, &c_info_to_meta(info), positions, limit, dict_block_bytes_limit())
    }
    pub(crate) unsafe fn finish(
        mut self,
        sw: &mut CStreamWriter,
        hdr: &mut CSiftSegHeaderData,
    ) -> Result<u32, SiftError> {
        self.state.flush_block(&mut self.output, dict_block_bytes_limit())?;
        let DictionaryOutput { entries, index, fst } = self.output;
        let state = self.state;
        hdr.nterms = state.nterms;
        for (sec, len, spool) in
            [(SIFT_SEC_DICT, state.dict_len, entries), (SIFT_SEC_DICTIDX, state.idx_bytes(), index)]
        {
            hdr.sections[sec].off = seg_sw_tell(sw);
            hdr.sections[sec].len = len;
            unsafe { spool.drain_into(sw) }?;
        }
        hdr.dictroot_off = seg_sw_tell(sw);
        hdr.dictroot_n = state.root_count();
        if !state.root.is_empty() {
            let root = unsafe {
                crate::guard::opt_slice(state.root.as_ptr().cast(), core::mem::size_of_val(state.root.as_slice()))
            };
            seg_sw_write(sw, root)?;
        }
        if state.fmt64 {
            let spool = match fst {
                Some(FstOutput::External(spool, estimate)) if estimate <= state.dict_len => Some(spool),
                Some(FstOutput::Local(builder, spool)) if builder.estimate() <= state.dict_len => {
                    builder.finish(|chunk| spool.write(chunk))?;
                    Some(spool)
                }
                Some(FstOutput::Local(builder, _)) => {
                    builder.discard();
                    None
                }
                _ => None,
            };
            let header = CSiftFstHeader {
                magic: SIFT_FST_MAGIC,
                version: SIFT_FST_VERSION,
                fst_bytes: spool.as_ref().map_or(0, RunSpool::len),
            };
            seg_sw_write(sw, bytes_of(&header))?;
            if let Some(spool) = spool {
                unsafe { spool.drain_into(sw) }?;
            }
        }
        let slots = state.nslots;
        state.finish();
        Ok(slots)
    }
}
