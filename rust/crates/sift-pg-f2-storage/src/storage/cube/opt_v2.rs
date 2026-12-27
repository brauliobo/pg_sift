use crate::f2::consts::{
    SIFT_OPT_DIR_MAGIC, SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_RESTART, SIFT_OPT_STREAM_VER_V2,
};
use core::{ptr, slice};
const OPT_DIR_HDR_SIZE: usize = 72;
/// Exact 32-byte C-ABI mirror of `SiftScopeOptStreamFooter` in `src/col/f2/cube/record.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct COptStreamFooter {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nframes: u32,
    pub nrestarts: u32,
    pub restarts_off: u64,
    pub lengths_off: u64,
}
/// Exact 72-byte C-ABI mirror of `SiftScopeOptDirHdr` in `src/col/f2/cube/record.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct COptDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub dset: COptStreamFooter,
    pub group: COptStreamFooter,
}
use crate::f2::storage::common::{read_u32_le, read_u64_le};
#[inline]
pub fn read_u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn decode_footer(b: &[u8], off: usize) -> COptStreamFooter {
    COptStreamFooter {
        magic: read_u32_le(b, off),
        version: read_u16_le(b, off + 4),
        flags: read_u16_le(b, off + 6),
        nframes: read_u32_le(b, off + 8),
        nrestarts: read_u32_le(b, off + 12),
        restarts_off: read_u64_le(b, off + 16),
        lengths_off: read_u64_le(b, off + 24),
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_opt_plan_dir(
    dset_magic: u32,
    dset_nframes: u32,
    dset_nrestarts: u32,
    group_magic: u32,
    group_nframes: u32,
    group_nrestarts: u32,
    dh_out: *mut COptDirHdr,
) {
    if dh_out.is_null() {
        return;
    }
    let mut off = OPT_DIR_HDR_SIZE as u64;
    let plan = |magic: u32, nframes: u32, nrestarts: u32, cur: &mut u64| -> COptStreamFooter {
        if nframes == 0 {
            return COptStreamFooter::default();
        }
        *cur = (*cur + 7) & !7;
        let restarts_off = *cur;
        *cur += u64::from(nrestarts) * 8;
        let lengths_off = *cur;
        *cur += u64::from(nframes) * 4;
        COptStreamFooter {
            magic,
            version: SIFT_OPT_STREAM_VER_V2,
            flags: 0,
            nframes,
            nrestarts,
            restarts_off,
            lengths_off,
        }
    };
    let dset = plan(dset_magic, dset_nframes, dset_nrestarts, &mut off);
    let group = plan(group_magic, group_nframes, group_nrestarts, &mut off);
    unsafe {
        ptr::write(
            dh_out,
            COptDirHdr {
                magic: SIFT_OPT_DIR_MAGIC,
                version: SIFT_OPT_STREAM_VER_V2,
                flags: 0,
                dset,
                group,
            },
        );
    }
}
pub(crate) unsafe fn sift_rs_opt_dir_read_footer(
    hdr_bytes: *const u8,
    hdr_len: usize,
    dir_total_len: u64,
    expect_magic: u32,
    ft_out: *mut COptStreamFooter,
) -> bool {
    unsafe {
        if hdr_bytes.is_null()
            || hdr_len < OPT_DIR_HDR_SIZE
            || dir_total_len < OPT_DIR_HDR_SIZE as u64
        {
            return false;
        }
        let raw = slice::from_raw_parts(hdr_bytes, hdr_len);
        let magic = read_u32_le(raw, 0);
        let version = read_u16_le(raw, 4);
        let flags = read_u16_le(raw, 6);
        if magic != SIFT_OPT_DIR_MAGIC || version != SIFT_OPT_STREAM_VER_V2 || flags != 0 {
            return false;
        }
        let src = if expect_magic == SIFT_OPT_STREAM_MAGIC_DSET {
            decode_footer(raw, 8)
        } else {
            decode_footer(raw, 40)
        };
        if src.magic != expect_magic
            || src.version != SIFT_OPT_STREAM_VER_V2
            || src.flags != 0
            || src.nframes == 0
        {
            return false;
        }
        let expect_restarts = src.nframes.div_ceil(SIFT_OPT_STREAM_RESTART);
        if src.nrestarts != expect_restarts {
            return false;
        }
        let (rbytes, lbytes) = (u64::from(src.nrestarts) * 8, u64::from(src.nframes) * 4);
        if src.restarts_off < OPT_DIR_HDR_SIZE as u64
            || src.restarts_off > dir_total_len
            || rbytes > dir_total_len - src.restarts_off
            || src.lengths_off != src.restarts_off + rbytes
            || lbytes > dir_total_len - src.lengths_off
        {
            return false;
        }
        if !ft_out.is_null() {
            ptr::write(ft_out, src);
        }
        true
    }
}
pub(crate) unsafe fn sift_rs_opt_verify_block(
    roff: u64,
    lens: *const u32,
    cnt: u32,
    pay_end: u64,
    off_io: &mut u64,
) -> bool {
    if cnt > 0 && lens.is_null() {
        return false;
    }
    let mut off = *off_io;
    if roff != off {
        return false;
    }
    if cnt > 0 {
        for &l in unsafe { slice::from_raw_parts(lens, cnt as usize) } {
            let lu = u64::from(l);
            if off > pay_end || lu > pay_end - off {
                return false;
            }
            off += lu;
        }
    }
    *off_io = off;
    true
}
