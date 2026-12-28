use super::*;
use sift_f2_l0::stage_slice::{
    stage_del_hash_fill, stage_del_hash_probe, stage_del_hash_size, stage_find_split_perm,
};
use sift_pg_base::host_result;
pub unsafe fn sift_stage_del_hash_find(dh: *const CStageDelHash, tid: u64) -> *const CPendDelRec {
    unsafe {
        let Some(dh) = dh.as_ref() else {
            return ptr::null();
        };
        let slots = raw_slice(dh.slots, dh.mask + 1);
        let found = stage_del_hash_probe(slots, dh.mask, tid, |idx| (*dh.ended.add(idx)).tid);
        match found {
            Some(idx) => dh.ended.add(idx),
            None => ptr::null(),
        }
    }
}
pub unsafe fn sift_stage_find_split_perm(
    rb: *const CRowBuf,
    perm: *const c_int,
    lo: c_int,
    hi: c_int,
    bound: *const u8,
) -> c_int {
    unsafe {
        let Some(rb_ref) = rb.as_ref() else {
            return lo;
        };
        if bound.is_null() {
            return lo;
        }
        let keys = raw_slice(rb_ref.keys, rb_ref.n.max(0) as usize);
        let perm_s = raw_slice(perm, hi.max(0) as usize);
        let b_s = raw_slice(bound, SIFT_BOUND_BYTES);
        let mut b_arr = [0u8; SIFT_BOUND_BYTES];
        b_arr.copy_from_slice(b_s);
        stage_find_split_perm(keys, perm_s, lo.max(0) as usize, hi.max(0) as usize, &b_arr) as i32
    }
}
#[derive(Debug)]
pub struct SiftR3StageAppendSlicePermArgs {
    pub rb: *const CRowBuf,
    pub perm: *const c_int,
    pub lo: c_int,
    pub hi: c_int,
    pub dels: *const CSliceStageDel,
    pub ndels: c_int,
    pub out: *mut CStringInfoData,
    pub raw_len_out: *mut usize,
}
pub unsafe fn sift_r3_stage_append_slice_perm(
    SiftR3StageAppendSlicePermArgs {
        rb,
        perm,
        lo,
        hi,
        dels,
        ndels,
        out,
        raw_len_out,
    }: SiftR3StageAppendSlicePermArgs,
) -> Result<(), SiftError> {
    unsafe {
        let l = append_slice_perm_impl(&*rb, perm, lo, hi, dels, ndels, &mut *out)?;
        *raw_len_out = l;
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_measure_slice(
    rb: *const CRowBuf,
    out_len: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let rb = unsafe { &*rb };
    if rb.n == 0 {
        *out_len = 0;
        return Ok(());
    }
    let mut out = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    sb_init(&mut out)?;
    let r = append_slice_perm_impl(rb, ptr::null(), 0, rb.n, ptr::null(), 0, &mut out);
    let len = out.len as usize;
    sb_free(&mut out);
    r?;
    *out_len = len;
    Ok(())
}
fn buffile_write_raw(
    out: *mut sift_abi::HostBufFile,
    data: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    unsafe { sift_pg_base::c::buffile_write(out, data, len) }
}
pub unsafe fn sift_r3_stage_stream_begin(
    out: *mut sift_abi::HostBufFile,
    fileno: &mut c_int,
    offset: &mut i64,
    written_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let shdr = CStageSliceHdr {
        magic: STAGE_SLICE_MAGIC,
        nchunks: 0,
        nrows: 0,
        ndels: 0,
    };
    sift_r3_stage_progress_spill(true);
    unsafe { host_result!(sift_r3_stage_buffile_tell(out, fileno, offset)) }?;
    let sz = core::mem::size_of::<CStageSliceHdr>();
    buffile_write_raw(out, (&raw const shdr).cast(), sz)?;
    *written_out = sz;
    Ok(())
}
pub unsafe fn sift_r3_stage_stream_chunk(
    rb: &CRowBuf,
    dels: *const CSliceStageDel,
    ndels: c_int,
    out: *mut sift_abi::HostBufFile,
    written_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let (rb_ref, del_s) = unsafe { (rb, raw_slice(dels, ndels.max(0) as usize)) };
    if rb_ref.n == 0 {
        *written_out = 0;
        return Ok(());
    }
    let (mut raw, mut comp_tmp, mut payload) = (Vec::new(), Vec::new(), Vec::new());
    let hdr = encode_chunk(crate::storage::build::stage_slice::EncodeChunkArgs {
        rb: rb_ref,
        perm: None,
        lo: 0,
        hi: rb_ref.n.max(0) as usize,
        row_base: 0,
        dels: del_s,
        raw: &mut raw,
        comp_tmp: &mut comp_tmp,
        payloads: &mut payload,
    });
    let hsz = core::mem::size_of::<CStageChunkHdr>();
    buffile_write_raw(out, (&raw const hdr).cast(), hsz)?;
    buffile_write_raw(out, payload.as_ptr(), payload.len())?;
    *written_out = hsz + payload.len();
    Ok(())
}
pub fn sift_r3_stage_stream_end(
    out: *mut sift_abi::HostBufFile,
    written_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let sentinel = CStageChunkHdr::default();
    let sz = core::mem::size_of::<CStageChunkHdr>();
    buffile_write_raw(out, (&raw const sentinel).cast(), sz)?;
    sift_r3_stage_progress_spill(false);
    *written_out = sz;
    Ok(())
}
pub unsafe fn sift_r3_stage_del_hash_build(
    ended: *const CPendDelRec,
    nended: c_int,
    out: *mut CStageDelHash,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = nended.max(0) as usize;
        let size = stage_del_hash_size(n);
        let slots_ptr = scope_alloc(size * 4, true)?.cast::<u32>();
        let (slots, recs) = (raw_slice_mut(slots_ptr, size), raw_slice(ended, n));
        stage_del_hash_fill(slots, recs.len(), |i| recs[i].tid);
        *out = CStageDelHash {
            ended,
            slots: slots_ptr,
            mask: size - 1,
        };
        Ok(())
    }
}
