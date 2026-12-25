//! C-ABI FFI exports for Format 2.5 `SEC_SCOPE_LIST_CUBE` (`0x0425`, `SLC1`)
//! (`src/col/f2/cube/list_cube.c`), backed by `sift_f2_cube::list_cube` + `CAbiHost`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::list_cube::{
    ListCubeBuilder, ListCubeReader, SiftScopeListCubeCell, SiftScopeListCubeGroup,
    SiftScopeListCubeHdr, merge_list_cubes,
};

use crate::c_host::{CAbiHost, sift_host_alloc, sift_host_free};
use crate::ffi_guard;
use crate::flip3_f2_storage::codec_ffi::export_vec_buf;

/// C-ABI mirror of `SiftScopeListCubeGroup` in `src/col/f2/cube/list_cube.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CListCubeGroup {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub pad: [u8; 3],
    pub str_leaf: [u16; 3],
    pub val_leaf: [u16; 2],
    pub val_is_float: [u8; 2],
    pub pad2: [u8; 2],
}

impl From<CListCubeGroup> for SiftScopeListCubeGroup {
    fn from(g: CListCubeGroup) -> Self {
        Self {
            parent_leaf: g.parent_leaf,
            nstr: g.nstr,
            nval: g.nval,
            complete: g.complete,
            str_leaf: g.str_leaf,
            val_leaf: g.val_leaf,
            val_is_float: g.val_is_float,
        }
    }
}

impl From<SiftScopeListCubeGroup> for CListCubeGroup {
    fn from(g: SiftScopeListCubeGroup) -> Self {
        Self {
            parent_leaf: g.parent_leaf,
            nstr: g.nstr,
            nval: g.nval,
            complete: g.complete,
            pad: [0; 3],
            str_leaf: g.str_leaf,
            val_leaf: g.val_leaf,
            val_is_float: g.val_is_float,
            pad2: [0; 2],
        }
    }
}

/// C-ABI mirror of `SiftScopeListCubeHdr` in `src/col/f2/cube/list_cube.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CListCubeHdr {
    pub magic: u32,
    pub version: u16,
    pub ngroups: u16,
    pub nkeys: u32,
    pub nstrings: u32,
    pub flags: u32,
    pub pad: u32,
    pub groups_off: u64,
    pub dict_off: u64,
    pub dict_bytes: u64,
    pub key_dir_off: u64,
    pub payload_off: u64,
}

impl From<SiftScopeListCubeHdr> for CListCubeHdr {
    fn from(h: SiftScopeListCubeHdr) -> Self {
        Self {
            magic: h.magic,
            version: h.version,
            ngroups: h.ngroups,
            nkeys: h.nkeys,
            nstrings: h.nstrings,
            flags: h.flags,
            pad: 0,
            groups_off: h.groups_off,
            dict_off: h.dict_off,
            dict_bytes: h.dict_bytes,
            key_dir_off: h.key_dir_off,
            payload_off: h.payload_off,
        }
    }
}

/// C-ABI mirror of `SiftScopeListCubeCell` in `src/col/f2/cube/list_cube.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CListCubeCell {
    pub group_idx: u8,
    pub pad: [u8; 3],
    pub month: i32,
    pub str_id: [i32; 3],
    pub elem_count: u64,
    pub val_count: [u64; 2],
    pub val_sum: [f64; 2],
    pub val_min: [f64; 2],
    pub val_max: [f64; 2],
}

impl From<SiftScopeListCubeCell> for CListCubeCell {
    fn from(c: SiftScopeListCubeCell) -> Self {
        Self {
            group_idx: c.group_idx,
            pad: [0; 3],
            month: c.month,
            str_id: c.str_id,
            elem_count: c.elem_count,
            val_count: c.val_count,
            val_sum: c.val_sum,
            val_min: c.val_min,
            val_max: c.val_max,
        }
    }
}

struct RsListCubeBuilder {
    inner: Option<ListCubeBuilder>,
}

/// # Safety
/// `groups` holds `ngroups` readable `CListCubeGroup` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_builder_new(
    groups: *const CListCubeGroup,
    ngroups: u16,
) -> *mut c_void {
    if groups.is_null() || ngroups == 0 {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `groups` holds `ngroups` readable entries.
    let gs: Vec<SiftScopeListCubeGroup> =
        unsafe { slice::from_raw_parts(groups, ngroups as usize) }
            .iter()
            .copied()
            .map(SiftScopeListCubeGroup::from)
            .collect();
    Box::into_raw(Box::new(RsListCubeBuilder {
        inner: Some(ListCubeBuilder::new(&gs)),
    }))
    .cast::<c_void>()
}

/// # Safety
/// `b` is null or a live handle returned by `sift_rs_slc_builder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_builder_drop(b: *mut c_void) {
    if !b.is_null() {
        // SAFETY: reconstructs Box created in `sift_rs_slc_builder_new`.
        drop(unsafe { Box::from_raw(b.cast::<RsListCubeBuilder>()) });
    }
}

/// # Safety
/// `b` is a live handle returned by `sift_rs_slc_builder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_builder_invalidate(b: *mut c_void, group_idx: u8) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller passes a valid `RsListCubeBuilder`.
    if let Some(bld) = unsafe { (*b.cast::<RsListCubeBuilder>()).inner.as_mut() } {
        bld.invalidate(group_idx);
    }
}

/// # Safety
/// `b` is a live handle; `strs`/`str_lens`/`str_nulls` hold `nstr` entries; `vals`/`val_nulls` hold `nval` entries.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_builder_add(
    b: *mut c_void,
    group_idx: u8,
    scope_key: i64,
    month: i32,
    strs: *const *const c_char,
    str_lens: *const u32,
    str_nulls: *const bool,
    vals: *const f64,
    val_nulls: *const bool,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller passes a valid `RsListCubeBuilder`.
    let Some(bld) = (unsafe { (*b.cast::<RsListCubeBuilder>()).inner.as_mut() }) else {
        return;
    };
    let mut str_opts: [Option<&[u8]>; 3] = [None; 3];
    let mut val_opts: [Option<f64>; 2] = [None; 2];
    if !strs.is_null() && !str_lens.is_null() && !str_nulls.is_null() {
        for (i, slot) in str_opts.iter_mut().enumerate() {
            // SAFETY: caller guarantees arrays hold at least `group.nstr <= 3` entries;
            // `ListCubeBuilder::add` only reads `0..group.nstr`.
            let is_null = unsafe { *str_nulls.add(i) };
            if !is_null {
                // SAFETY: valid when non-null.
                let sp = unsafe { *strs.add(i) };
                // SAFETY: valid when non-null.
                let sl = unsafe { *str_lens.add(i) } as usize;
                let bytes = if sl == 0 || sp.is_null() {
                    &[][..]
                } else {
                    // SAFETY: caller guarantees `sp` holds `sl` readable bytes.
                    unsafe { slice::from_raw_parts(sp.cast::<u8>(), sl) }
                };
                *slot = Some(bytes);
            }
        }
    }
    if !vals.is_null() && !val_nulls.is_null() {
        for (i, slot) in val_opts.iter_mut().enumerate() {
            // SAFETY: caller guarantees arrays hold at least `group.nval <= 2` entries.
            let is_null = unsafe { *val_nulls.add(i) };
            if !is_null {
                // SAFETY: valid when non-null.
                *slot = Some(unsafe { *vals.add(i) });
            }
        }
    }
    bld.add(group_idx, scope_key, month, &str_opts, &val_opts);
}

/// # Safety
/// `b` is a live handle; `wrote_out` and `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_builder_finish(
    b: *mut c_void,
    wrote_out: *mut bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !wrote_out.is_null() {
            // SAFETY: caller guarantees `wrote_out` is writable.
            unsafe { *wrote_out = false };
        }
        if b.is_null() {
            // SAFETY: caller guarantees `out_*` are writable.
            unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
            return Ok(());
        }
        // SAFETY: caller passes a valid `RsListCubeBuilder`.
        let Some(bld) = (unsafe { (*b.cast::<RsListCubeBuilder>()).inner.take() }) else {
            // SAFETY: caller guarantees `out_*` are writable.
            unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
            return Ok(());
        };
        let buf = bld.finish(Some(&CAbiHost))?;
        // SAFETY: caller guarantees `wrote_out` and `out_*` are writable.
        unsafe { export_opt_cube(buf, wrote_out, out_ptr, out_len, out_cap) };
        Ok(())
    })
}

unsafe fn export_opt_cube(
    res: Option<Vec<u8>>,
    wrote_out: *mut bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    let (wrote, buf) = match res {
        Some(b) => (true, b),
        None => (false, Vec::new()),
    };
    if wrote && !wrote_out.is_null() {
        // SAFETY: caller guarantees `wrote_out` is writable.
        unsafe { *wrote_out = true };
    }
    // SAFETY: caller guarantees `out_*` are writable.
    unsafe { export_vec_buf(buf, out_ptr, out_len, out_cap) };
}

/// # Safety
/// `secs` and `lens` hold `nsrc` entries; each `secs[i]` holds `lens[i]` bytes; `wrote_out` and `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_merge(
    secs: *const *const u8,
    lens: *const u64,
    nsrc: u32,
    wrote_out: *mut bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !wrote_out.is_null() {
            // SAFETY: caller guarantees `wrote_out` is writable.
            unsafe { *wrote_out = false };
        }
        if nsrc == 0 || secs.is_null() || lens.is_null() {
            // SAFETY: caller guarantees `out_*` are writable.
            unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
            return Ok(());
        }
        // SAFETY: caller guarantees `secs` and `lens` hold `nsrc` entries.
        let sp = unsafe { slice::from_raw_parts(secs, nsrc as usize) };
        // SAFETY: caller guarantees `lens` holds `nsrc` entries.
        let sl = unsafe { slice::from_raw_parts(lens, nsrc as usize) };
        let mut slices: Vec<&[u8]> = Vec::with_capacity(nsrc as usize);
        for (&p, &l) in sp.iter().zip(sl.iter()) {
            // SAFETY: caller guarantees `p` holds `l` readable bytes when non-null.
            slices.push(unsafe { crate::guard::opt_slice(p, l as usize) });
        }
        let buf = merge_list_cubes(&slices, Some(&CAbiHost))?;
        // SAFETY: caller guarantees `wrote_out` and `out_*` are writable.
        unsafe { export_opt_cube(buf, wrote_out, out_ptr, out_len, out_cap) };
        Ok(())
    })
}

/// # Safety
/// `bytes` holds `len` readable bytes; `hdr_out` is writable; `groups_out` is null or holds 4 writable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_read_header(
    bytes: *const u8,
    len: u64,
    hdr_out: *mut CListCubeHdr,
    groups_out: *mut CListCubeGroup,
) -> bool {
    if bytes.is_null() || len == 0 || hdr_out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(bytes, len as usize) };
    let Ok(r) = ListCubeReader::open(raw) else {
        return false;
    };
    // SAFETY: `hdr_out` checked non-null.
    unsafe { ptr::write(hdr_out, CListCubeHdr::from(r.hdr)) };
    if !groups_out.is_null() {
        for (i, &g) in r.groups.iter().enumerate() {
            // SAFETY: caller guarantees `groups_out` holds `SIFT_SLC_MAX_GROUPS` entries.
            unsafe { ptr::write(groups_out.add(i), CListCubeGroup::from(g)) };
        }
    }
    true
}

/// # Safety
/// `bytes` holds `len` readable bytes; `offs_out`/`data_out` receive `palloc`'d buffers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_read_dict(
    bytes: *const u8,
    len: u64,
    offs_out: *mut *mut u32,
    data_out: *mut *mut c_char,
) -> bool {
    if bytes.is_null() || len == 0 || offs_out.is_null() || data_out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(bytes, len as usize) };
    let Ok(r) = ListCubeReader::open(raw) else {
        return false;
    };
    let Ok(dict) = r.read_dict() else {
        return false;
    };
    let n = dict.len();
    let total_bytes: usize = dict.iter().map(|s| s.len()).sum();
    let mut eb = SiftErrBuf::default();
    // SAFETY: allocates `(n + 1)` u32s in `CurrentMemoryContext`.
    let offs_p = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (n + 1) * core::mem::size_of::<u32>(),
            4,
            false,
            &mut eb,
        )
    }
    .cast::<u32>();
    if offs_p.is_null() {
        return false;
    }
    // SAFETY: allocates `max(total_bytes, 1)` bytes in `CurrentMemoryContext`.
    let data_p = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            total_bytes.max(1),
            1,
            false,
            &mut eb,
        )
    }
    .cast::<u8>();
    if data_p.is_null() {
        // SAFETY: frees `offs_p` allocated above.
        unsafe { sift_host_free(offs_p.cast::<c_void>()) };
        return false;
    }
    let mut off = 0usize;
    // SAFETY: `offs_p` has `n + 1` slots and `data_p` has `total_bytes` writable bytes.
    unsafe {
        *offs_p = 0;
        for (i, s) in dict.iter().enumerate() {
            if !s.is_empty() {
                ptr::copy_nonoverlapping(s.as_ptr(), data_p.add(off), s.len());
            }
            off += s.len();
            *offs_p.add(i + 1) = off as u32;
        }
        *offs_out = offs_p;
        *data_out = data_p.cast::<c_char>();
    }
    true
}

/// # Safety
/// `bytes` holds `len` readable bytes; `cells_out`/`ncells_out` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_slc_read_key(
    bytes: *const u8,
    len: u64,
    scope_key: i64,
    cells_out: *mut *mut CListCubeCell,
    ncells_out: *mut u32,
) -> bool {
    if !cells_out.is_null() {
        // SAFETY: caller guarantees `cells_out` is writable.
        unsafe { *cells_out = ptr::null_mut() };
    }
    if !ncells_out.is_null() {
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = 0 };
    }
    if bytes.is_null() || len == 0 || cells_out.is_null() || ncells_out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(bytes, len as usize) };
    let Ok(r) = ListCubeReader::open(raw) else {
        return false;
    };
    let Ok(cells) = r.read_key(scope_key, Some(&CAbiHost)) else {
        return false;
    };
    if cells.is_empty() {
        return false;
    }
    let mut eb = SiftErrBuf::default();
    // SAFETY: allocates `cells.len()` `CListCubeCell`s in `CurrentMemoryContext`.
    let dst = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            cells.len() * core::mem::size_of::<CListCubeCell>(),
            8,
            false,
            &mut eb,
        )
    }
    .cast::<CListCubeCell>();
    if dst.is_null() {
        return false;
    }
    for (i, c) in cells.iter().copied().enumerate() {
        // SAFETY: `i < cells.len()`.
        unsafe { ptr::write(dst.add(i), CListCubeCell::from(c)) };
    }
    // SAFETY: `cells_out` and `ncells_out` checked non-null.
    unsafe {
        *cells_out = dst;
        *ncells_out = cells.len() as u32;
    }
    true
}
