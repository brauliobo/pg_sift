use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use core::ffi::{c_char, c_void};
use core::{ptr, slice};
use sift_ht::distinct::{DICTSEEN_MAX_BYTES, DICTSEEN_MAX_CODES, DictSeen, DictSrc};
const DICTSEEN_MIN_CAP_PG: usize = 256 * 1024;
const DICTSEEN_MAX_CAP_PG: usize = PG_MAX_ALLOC_SIZE / 4;
/// C-ABI mirror of `SiftDictSrc` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictSrc {
    pub gen_id: u64,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}
#[derive(Debug)]
pub struct SiftRsDictSeen {
    inner: DictSeen,
    pending_data: Vec<u8>,
    pending_lens: Vec<u32>,
    cursor_idx: usize,
    cursor_off: usize,
}
impl SiftRsDictSeen {
    fn reset_pending(&mut self) {
        self.pending_data.clear();
        self.pending_lens.clear();
        self.cursor_idx = 0;
        self.cursor_off = 0;
    }
}
unsafe fn to_dict_src<'a>(src: *const CSiftDictSrc) -> Option<DictSrc<'a>> {
    unsafe {
        let s = src.as_ref()?;
        let n = s.n as usize;
        if s.off.is_null() {
            return None;
        }
        let offsets = slice::from_raw_parts(s.off, n + 1);
        let total = offsets[n] as usize;
        let bytes = if total == 0 || s.bytes.is_null() {
            &[]
        } else {
            slice::from_raw_parts(s.bytes.cast::<u8>(), total)
        };
        Some(DictSrc {
            gen_id: s.gen_id,
            offsets,
            bytes,
        })
    }
}
pub extern "C" fn sift_rs_dictseen_create(cap_bytes: u64) -> *mut SiftRsDictSeen {
    let clamped = (cap_bytes as usize).clamp(DICTSEEN_MIN_CAP_PG, DICTSEEN_MAX_CAP_PG);
    let state = Box::new(SiftRsDictSeen {
        inner: DictSeen::with_exact_cap(clamped),
        pending_data: Vec::new(),
        pending_lens: Vec::new(),
        cursor_idx: 0,
        cursor_off: 0,
    });
    Box::into_raw(state)
}
pub unsafe extern "C" fn sift_rs_dictseen_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<SiftRsDictSeen>())) };
    }
}
pub unsafe extern "C" fn sift_dictseen_fits(src: *const CSiftDictSrc) -> bool {
    unsafe {
        let Some(s) = src.as_ref() else {
            return false;
        };
        if s.off.is_null() {
            return false;
        }
        let n = s.n as usize;
        let total = (*s.off.add(n)) as usize;
        n <= DICTSEEN_MAX_CODES && total <= DICTSEEN_MAX_BYTES
    }
}
pub unsafe extern "C" fn sift_rs_dictseen_batch(
    d: *mut SiftRsDictSeen,
    src: *const CSiftDictSrc,
    code: *const u32,
    take: *const u64,
    valid: *const u64,
    n_raw: u16,
) -> bool {
    unsafe {
        let Some(st) = d.as_mut() else {
            return false;
        };
        let Some(dsrc) = to_dict_src(src) else {
            return false;
        };
        if !dsrc.fits() {
            return false;
        }
        st.reset_pending();
        let n_rows = n_raw as usize;
        let n_words = n_rows.div_ceil(64);
        let (codes, take_s) = (
            crate::guard::opt_slice(code, n_rows),
            crate::guard::opt_slice(take, n_words),
        );
        let valid_s = if n_words == 0 || valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(valid, n_words))
        };
        let mut tmp_data = core::mem::take(&mut st.pending_data);
        let mut tmp_lens = core::mem::take(&mut st.pending_lens);
        let ok = st
            .inner
            .add_batch(&dsrc, codes, take_s, valid_s, n_rows, |bytes| {
                tmp_data.extend_from_slice(bytes);
                tmp_lens.push(bytes.len() as u32);
            });
        st.pending_data = tmp_data;
        st.pending_lens = tmp_lens;
        ok
    }
}
pub unsafe extern "C" fn sift_rs_dictseen_part(d: *mut SiftRsDictSeen, src: *const CSiftDictSrc) {
    unsafe {
        let Some(st) = d.as_mut() else {
            return;
        };
        let Some(dsrc) = to_dict_src(src) else {
            return;
        };
        st.reset_pending();
        let mut tmp_data = core::mem::take(&mut st.pending_data);
        let mut tmp_lens = core::mem::take(&mut st.pending_lens);
        st.inner.add_whole_part(&dsrc, |bytes| {
            tmp_data.extend_from_slice(bytes);
            tmp_lens.push(bytes.len() as u32);
        });
        st.pending_data = tmp_data;
        st.pending_lens = tmp_lens;
    }
}
pub unsafe extern "C" fn sift_rs_dictseen_exact(d: *mut SiftRsDictSeen, count: *mut u64) -> bool {
    unsafe {
        let Some(st) = d.as_mut() else {
            return false;
        };
        st.reset_pending();
        let mut tmp_data = core::mem::take(&mut st.pending_data);
        let mut tmp_lens = core::mem::take(&mut st.pending_lens);
        let exact = st.inner.exact(|bytes| {
            tmp_data.extend_from_slice(bytes);
            tmp_lens.push(bytes.len() as u32);
        });
        st.pending_data = tmp_data;
        st.pending_lens = tmp_lens;
        let cnt = exact.unwrap_or_else(|| st.inner.count());
        sift_pg_base::guard::write_opt(count, cnt);
        exact.is_some()
    }
}
pub unsafe extern "C" fn sift_rs_dictseen_drain(d: *mut SiftRsDictSeen) {
    let Some(st) = (unsafe { d.as_mut() }) else {
        return;
    };
    st.reset_pending();
    let mut tmp_data = core::mem::take(&mut st.pending_data);
    let mut tmp_lens = core::mem::take(&mut st.pending_lens);
    st.inner.drain(|bytes| {
        tmp_data.extend_from_slice(bytes);
        tmp_lens.push(bytes.len() as u32);
    });
    st.pending_data = tmp_data;
    st.pending_lens = tmp_lens;
}
pub unsafe extern "C" fn sift_rs_dictseen_next_emit(
    d: *mut SiftRsDictSeen,
    bytes_out: *mut *const u8,
    len_out: *mut u32,
) -> bool {
    unsafe {
        let Some(st) = d.as_mut() else {
            return false;
        };
        if st.cursor_idx >= st.pending_lens.len() {
            st.reset_pending();
            return false;
        }
        let len = st.pending_lens[st.cursor_idx];
        let off = st.cursor_off;
        st.cursor_idx += 1;
        st.cursor_off = off + len as usize;
        let ptr_val = if len == 0 {
            ptr::null()
        } else {
            st.pending_data.as_ptr().add(off)
        };
        sift_pg_base::guard::write_opt(bytes_out, ptr_val);
        sift_pg_base::guard::write_opt(len_out, len);
        true
    }
}
pub unsafe extern "C" fn sift_rs_dictseen_count(d: *const SiftRsDictSeen) -> u64 {
    unsafe { d.as_ref() }.map_or(0, |st| st.inner.count())
}
pub unsafe extern "C" fn sift_rs_dictseen_bytes(d: *const SiftRsDictSeen) -> u64 {
    unsafe { d.as_ref() }.map_or(0, |st| st.inner.memory_bytes() as u64)
}
