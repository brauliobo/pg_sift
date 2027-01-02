use crate::abi::src::{SiftColSourceC, SiftDirSnapshotC};
use crate::abi::ws::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};

use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::guard::call_host;
use crate::scan::source::scan_add_mem_impl;
use crate::scan::unit::col_hf_deleted_impl;
use crate::scan::{COLO_TABLE, SIFT_COLO_NOWBUF, dir_bytes, dvec_open_try};
use crate::tomb::abi::{CSiftTombLog, CSiftTombMemo};
use crate::wbuf::batches::sift_rs_cwbuf_batches_keys;
use crate::wbuf::core_wbuf::wbuf_key_leaf_ref;
use crate::wbuf::pending::cwbuf_flush_impl;
use crate::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SiftCWbufKeysC, block_sb};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_XID;
use sift_host::SiftError;

use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{RelFields, borrow::PgRef};
use sift_pg_col::settings::SIFT_COL_HF_BLOCK_HITS;
const COLVIEW_DIR_OFF: usize = size_of::<ColViewHdrC>();
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColViewHdrC {
    heap_sbs: u32,
    ends: bool,
}

pub(crate) unsafe fn scan_view_load_impl(
    src: &mut SiftColSourceC,
    heap: &HostRel,
    view: Option<PgRef<'_, ColViewHdrC>>,
    keys: Option<&SiftKeyRangeC>,
) -> Result<bool, SiftError> {
    unsafe {
        if let Some(view) = view {
            let view = view.as_ptr();
            let hdr = &*view;
            let dir_copy = crate::leaf::pg::dir_copy(view.add(1).cast())?;
            src.dir = dir_copy.cast::<SiftDirSnapshotC>();
            src.heap_sbs = hdr.heap_sbs;
            return Ok(hdr.ends);
        }
        let (index, flags) = (src.storage(), src.flags);
        let _ = cwbuf_flush_impl(index)?;
        let nblocks = heap.blocks()?;
        let scope = (flags & crate::scan::SIFT_COLO_SCOPE) != 0;
        let dir = crate::seg::core_exports::scan_directory(index, scope, keys.map(|k| &*ptr::from_ref(k).cast()))?;
        src.dir = core::mem::ManuallyDrop::new(dir).0.as_ptr().cast();
        src.heap_sbs = if nblocks == 0 { 0 } else { block_sb(nblocks - 1) + 1 };
        if let Some(keys) = keys {
            src.keys = *keys;
        }
        Ok(false)
    }
}
pub unsafe fn sift_col_view_size(src: &SiftColSourceC) -> usize {
    COLVIEW_DIR_OFF + dir_bytes(src.directory())
}
pub(crate) unsafe fn sift_col_view_export(src: &SiftColSourceC, buf: &mut [core::mem::MaybeUninit<u8>]) {
    let (header, dir) = buf.split_at_mut(COLVIEW_DIR_OFF);
    unsafe {
        header.as_mut_ptr().cast::<ColViewHdrC>().write_unaligned(ColViewHdrC { heap_sbs: src.heap_sbs, ends: true });
        dir.copy_from_slice(opt_slice(src.dir.cast(), dir_bytes(src.directory())));
    }
}
pub(crate) unsafe fn scan_load_wbuf_keys_impl(
    src: &mut SiftColSourceC,
    keys: Option<&SiftCWbufKeysC>,
) -> Result<(), SiftError> {
    unsafe {
        let (index, mcxt, schema, dir) = (src.storage().as_ptr(), src.mcxt, src.schema, &*src.dir);
        let mut partial = false;
        for seg in dir.segs() {
            if seg.kind != SIFT_SEG_WBUF_OPEN && seg.kind != SIFT_SEG_WBUF_SEALED {
                continue;
            }
            let mut stamp: u32 = INVALID_XID;
            let token = src.wtok.as_mut().map(|tokens| tokens.push_mut(Default::default()));
            let (seg_partial, bs) = sift_rs_cwbuf_batches_keys(
                &*index,
                seg,
                &*schema,
                dir.version,
                keys,
                mcxt.as_ref(),
                token,
                Some(&mut stamp),
            )?;
            partial |= seg_partial;
            for b in bs {
                scan_add_mem_impl(src, b.as_ref(), true, stamp);
            }
        }
        if partial {
            src.wtok = None;
            src.mem_keys = *keys.ok_or_else(|| SiftError::invariant("partial write buffer read without keys"))?;
        }
        src.mem_partial = partial;
        src.mem_loaded = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_scan_load_wbuf(src: &mut SiftColSourceC) -> Result<(), sift_host::SiftError> {
    unsafe { scan_load_wbuf_keys_impl(src, None) }
}
pub unsafe fn scan_load_mem_impl(src: &mut SiftColSourceC, preds: &[SiftColPredC]) -> Result<(), SiftError> {
    unsafe {
        let (flags, index, mem_partial, mem_loaded, mem_keys) =
            { (src.flags, src.storage(), src.mem_partial, src.mem_loaded, src.mem_keys) };
        if (flags & SIFT_COLO_NOWBUF) != 0 {
            return Ok(());
        }
        let mut keys = SiftCWbufKeysC { leaf: -1, lo: i64::MIN, hi: i64::MAX };
        let mut has_keys = false;
        if (flags & COLO_TABLE) == 0 {
            let leaf = wbuf_key_leaf_ref(index);
            if leaf >= 0 {
                keys.leaf = leaf;
                for p in preds {
                    if p.col != leaf || p.nvals < 1 {
                        continue;
                    }
                    let vals = opt_slice(p.vals, p.nvals as usize);
                    let v0 = vals[0].v as i64;
                    match p.op as u32 {
                        SIFT_COL_CMP_EQ => {
                            keys.lo = keys.lo.max(v0);
                            keys.hi = keys.hi.min(v0);
                        }
                        SIFT_COL_CMP_LT => {
                            keys.hi = keys.hi.min(if v0 == i64::MIN { i64::MIN } else { v0 - 1 });
                            if v0 == i64::MIN {
                                keys.lo = i64::MAX;
                            }
                        }
                        SIFT_COL_CMP_LE => keys.hi = keys.hi.min(v0),
                        SIFT_COL_CMP_GT => {
                            keys.lo = keys.lo.max(if v0 == i64::MAX { i64::MAX } else { v0 + 1 });
                            if v0 == i64::MAX {
                                keys.hi = i64::MIN;
                            }
                        }
                        SIFT_COL_CMP_GE => keys.lo = keys.lo.max(v0),
                        SIFT_COL_CMP_IN => {
                            let (mut lo, mut hi) = (v0, v0);
                            for val in &vals[1..] {
                                let vk = val.v as i64;
                                lo = lo.min(vk);
                                hi = hi.max(vk);
                            }
                            keys.lo = keys.lo.max(lo);
                            keys.hi = keys.hi.min(hi);
                        }
                        _ => continue,
                    }
                    has_keys = true;
                }
            }
        }
        let mut requested = has_keys.then_some(&keys);
        let mut loaded = mem_loaded;
        if mem_partial && !(has_keys && keys.leaf == mem_keys.leaf && keys.lo >= mem_keys.lo && keys.hi <= mem_keys.hi)
        {
            src.mem.clear();
            src.wtok = Some(Vec::new());
            src.mem_loaded = false;
            src.mem_partial = false;
            loaded = false;
            requested = None;
        }
        if !loaded {
            scan_load_wbuf_keys_impl(src, requested)?;
        }
        Ok(())
    }
}
pub use self::scan_load_mem_impl as sift_rs_scan_load_mem;
pub(crate) unsafe fn col_hf_block_any_impl(src: &mut SiftColSourceC, blk: u32) -> Result<bool, SiftError> {
    {
        let Some(slot) = src.hfblocks.slot(src.hfgen, blk) else { return col_hf_deleted_impl(src, blk, 1, None) };
        if let Some(any) = src.hfblocks.entry(slot).any {
            SIFT_COL_HF_BLOCK_HITS.fetch_add(1, Ordering::Relaxed);
            return Ok(any);
        }
        let any = col_hf_deleted_impl(src, blk, 1, None)?;
        src.hfblocks.entry(slot).any = Some(any);
        Ok(any)
    }
}
pub(crate) unsafe fn col_hf_block_gone_impl(
    src: &mut SiftColSourceC,
    blk: u32,
    gone: &mut [u64; SIFT_OFFMASK_WORDS],
) -> Result<bool, SiftError> {
    unsafe {
        let slot = src.hfblocks.slot(src.hfgen, blk);
        if let Some((ok, offsets)) = slot.and_then(|i| src.hfblocks.entry(i).gone) {
            SIFT_COL_HF_BLOCK_HITS.fetch_add(1, Ordering::Relaxed);
            *gone = offsets;
            return Ok(ok);
        }
        let log = src.hf_log().ok_or_else(|| SiftError::invariant("missing tombstone log"))?.as_ptr();
        let (log, memo) = (&mut *log.cast::<CSiftTombLog>(), (&raw mut src.hfmemo).cast::<CSiftTombMemo>().as_mut());
        let ok = log.deleted_offsets(src.storage(), &*src.snap, blk, 4096, gone, memo)?;
        if let Some(slot) = slot {
            src.hfblocks.entry(slot).gone = Some((ok, *gone));
        }
        Ok(ok)
    }
}
pub unsafe fn sift_rs_col_dv_open(src: &mut SiftColSourceC) -> Result<(), SiftError> {
    call_host(|eb| dvec_open_try(src, eb))
}
