//! `SIFT_TESTING` SQL test orchestration for Format 1 write buffers
//! (replaces `src/col/f1/wbuf_test.c` row generation, validation, and SRF loops).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_XID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::ffi_guard;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::batch_copy::sift_cbatch_row;
use crate::flip2_f1::{SIFT_COL_DICT_MAX_ENTRY, SiftColBatchC};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_check_interrupts, sift_cpg_cstr_to_text, sift_cpg_pfree, sift_cpg_srf_put,
};
use crate::r3_f1_ws_ffi::wbuf::batches::{
    sift_rs_cwbuf_batches, sift_rs_cwbuf_batches_keys, sift_rs_cwbuf_batches_shared,
};
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::sift_rs_cwbuf_append;
use crate::r3_f1_ws_ffi::wbuf::lookup::{
    sift_rs_cwbuf_bulkdelete, sift_rs_cwbuf_pages, sift_rs_cwbuf_summary, sift_rs_cwbuf_verify,
};
use crate::r3_f1_ws_ffi::wbuf::read::{sift_cwbuf_close, sift_rs_cwbuf_next, sift_rs_cwbuf_open};
use crate::r3_f1_ws_ffi::wbuf::{
    SIFT_COL_FORMAT_WBUFKEY, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SIFT_WBUFPAGE_KEYS,
    SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT, SiftCWbufHintC, SiftCWbufKeysC,
    SiftCWbufReaderC, SiftSegEntryC, block_sb, key_block,
};

const NCOLS: usize = 10;
const ID_BITS: u32 = 24;
const ID_MASK: u64 = (1u64 << ID_BITS) - 1;
const ID_MUL: u64 = 0x9E37_79B1;
const WORDS: [&[u8]; 7] = [
    b"open",
    b"paid",
    b"shipped",
    b"returned",
    b"grocery",
    b"toys",
    b"garden",
];

static SMALL_ROWS: AtomicBool = AtomicBool::new(false);

/// C-ABI mirror of `SiftExtent` (`src/core/f1/store/store.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct SiftExtentC {
    first: u32,
    nblocks: u32,
}

/// Host callbacks from `col_f1_test_g.c` for PG buffer-lock/lane-page leaves.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WbufTestCbs {
    pub lock_busy: unsafe extern "C" fn(
        index: *mut c_void,
        hint: *mut SiftCWbufHintC,
        rnd: u64,
        bufs: *mut c_int,
    ) -> c_int,
    pub unlock_busy: unsafe extern "C" fn(bufs: *const c_int, n: c_int),
    pub set_fail_grow: unsafe extern "C" fn(n: c_int),
    pub lane_blocks: unsafe extern "C" fn(
        index: *mut c_void,
        e: *const SiftSegEntryC,
        nb: *mut c_int,
    ) -> *mut u32,
    pub page_head: unsafe extern "C" fn(
        index: *mut c_void,
        blk: u32,
        nrecs: *mut u16,
        flags: *mut u16,
        kmin: *mut i64,
        kmax: *mut i64,
    ),
    pub lanes_used: unsafe extern "C" fn(index: *mut c_void, e: *const SiftSegEntryC) -> c_int,
    pub global_rand_u64: unsafe extern "C" fn() -> u64,
}

fn wt_put<const N: usize>(
    rsi: *mut c_void,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), eb) })
}

unsafe extern "C" {
    fn pg_prng_seed(state: *mut Prng, seed: u64);
    fn pg_prng_uint64(state: *mut Prng) -> u64;
    fn pg_prng_uint64_range(state: *mut Prng, rmin: u64, rmax: u64) -> u64;
    fn pg_prng_bool(state: *mut Prng) -> bool;
    fn pg_prng_double(state: *mut Prng) -> f64;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Prng {
    s0: u64,
    s1: u64,
}

impl Prng {
    fn seed(x: u64) -> Self {
        let mut st = Self { s0: 0, s1: 0 };
        unsafe { pg_prng_seed(&mut st, x) };
        st
    }

    fn next_u64(&mut self) -> u64 {
        unsafe { pg_prng_uint64(self) }
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        unsafe { pg_prng_uint64_range(self, lo, hi) }
    }

    fn next_bool(&mut self) -> bool {
        unsafe { pg_prng_bool(self) }
    }

    fn next_f64(&mut self) -> f64 {
        unsafe { pg_prng_double(self) }
    }
}

fn tid_of(id: u64) -> CItemPointerData {
    let pos = id.wrapping_mul(ID_MUL) & ID_MASK;
    let blk = (pos >> 7) as u32;
    let off = ((pos & 127) + 1) as u16;
    CItemPointerData {
        bi_hi: (blk >> 16) as u16,
        bi_lo: blk as u16,
        ip_posid: off,
    }
}

fn id_of(tid: &CItemPointerData) -> u64 {
    let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
    let pos = (blk << 7) | u64::from(tid.ip_posid.saturating_sub(1));
    let mut inv = ID_MUL;
    for _ in 0..5 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(ID_MUL.wrapping_mul(inv)));
    }
    pos.wrapping_mul(inv) & ID_MASK
}

struct OwnedTestRow {
    val: [SiftColValueC; NCOLS],
    elems: [Vec<SiftColValueC>; NCOLS],
    elem_ptrs: [*mut SiftColValueC; NCOLS],
    _strings: Vec<Vec<u8>>,
    tid: CItemPointerData,
}

impl OwnedTestRow {
    fn as_row(&mut self) -> SiftColRowC {
        for c in 0..NCOLS {
            self.elem_ptrs[c] = if self.elems[c].is_empty() {
                ptr::null_mut()
            } else {
                self.elems[c].as_mut_ptr()
            };
        }
        SiftColRowC {
            tid: self.tid,
            ncols: NCOLS as c_int,
            val: self.val.as_mut_ptr(),
            elem: self.elem_ptrs.as_mut_ptr(),
        }
    }
}

fn gen_str(st: &mut Prng, strings: &mut Vec<Vec<u8>>, v: &mut SiftColValueC, vocab: bool) {
    let r = st.range(0, 99);
    if vocab && r < 80 {
        let w = WORDS[st.range(0, (WORDS.len() - 1) as u64) as usize];
        v.v = w.as_ptr() as usize;
        v.len = w.len() as u32;
        return;
    }
    let small = SMALL_ROWS.load(Ordering::Relaxed);
    let len = if small {
        if r < 10 { 0 } else { st.range(1, 24) as usize }
    } else if r < 2 {
        SIFT_COL_DICT_MAX_ENTRY as usize
    } else if r < 4 {
        st.range(256, 20000) as usize
    } else if r < 10 {
        0
    } else {
        st.range(1, 24) as usize
    };
    let mut buf = Vec::with_capacity(len + 1);
    for _ in 0..len {
        buf.push(st.range(0, 255) as u8);
    }
    buf.push(0);
    v.v = buf.as_ptr() as usize;
    v.len = len as u32;
    strings.push(buf);
}

fn gen_double(st: &mut Prng) -> f64 {
    match st.range(0, 19) {
        0 => f64::NAN,
        1 => -0.0,
        2 => {
            if st.next_bool() {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            }
        }
        _ => (st.next_f64() - 0.5) * 1e6,
    }
}

fn gen_int(st: &mut Prng) -> i64 {
    match st.range(0, 19) {
        0 => i64::MIN,
        1 => i64::MAX,
        2 | 3 => st.next_u64() as i64,
        _ => (st.range(0, 2000) as i64) - 1000,
    }
}

fn gen_value(st: &mut Prng, def: &SiftColDef, strings: &mut Vec<Vec<u8>>, v: &mut SiftColValueC) {
    let r = st.range(0, 99);
    // SAFETY: zero-init C struct.
    *v = unsafe { MaybeUninit::zeroed().assume_init() };
    if r < 10 {
        v.isnull = true;
        v.overflow = r < 2;
        return;
    }
    match def.store {
        SIFT_COLS_INT => v.v = gen_int(st) as usize,
        SIFT_COLS_F4 => {
            let f = gen_double(st) as f32 as f64;
            v.v = f.to_bits() as usize;
        }
        SIFT_COLS_F8 => {
            let f = gen_double(st);
            v.v = f.to_bits() as usize;
        }
        SIFT_COLS_STR => gen_str(st, strings, v, def.id == 2 || def.id == 6),
        _ => {}
    }
}

fn gen_row(sc: *const SiftColSchema, seed: u64, id: u64) -> OwnedTestRow {
    let mut st = Prng::seed(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(id));
    // SAFETY: zero-init fixed arrays.
    let mut val: [SiftColValueC; NCOLS] = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut elems: [Vec<SiftColValueC>; NCOLS] = core::array::from_fn(|_| Vec::new());
    let mut strings = Vec::new();
    // SAFETY: reads `sc->cols[..NCOLS]`.
    let cols = unsafe { core::slice::from_raw_parts((*sc).cols, NCOLS) };
    for c in 1..NCOLS {
        if cols[c].parent < 0 && c != 5 {
            gen_value(&mut st, &cols[c], &mut strings, &mut val[c]);
        }
    }
    val[0].v = id as usize;
    if SMALL_ROWS.load(Ordering::Relaxed) && !val[1].isnull {
        val[1].v = id as usize;
    }
    if id % 1000 == 999 {
        val[5].v = (600 + st.range(0, 2400)) as usize;
    } else if st.range(0, 9) == 0 {
        val[5].isnull = true;
        val[5].overflow = st.next_bool();
    } else {
        val[5].v = st.range(0, 5) as usize;
    }
    let nitems = if val[5].isnull {
        0usize
    } else {
        val[5].v as i64 as usize
    };
    if !val[5].isnull {
        for c in 6..NCOLS {
            elems[c].resize(nitems, unsafe { MaybeUninit::zeroed().assume_init() });
            for j in 0..nitems {
                gen_value(&mut st, &cols[c], &mut strings, &mut elems[c][j]);
            }
        }
    }
    OwnedTestRow {
        val,
        elems,
        elem_ptrs: [ptr::null_mut(); NCOLS],
        _strings: strings,
        tid: tid_of(id),
    }
}

fn differs(what: &str, id: u64, leaf: i16, j: usize) -> SiftError {
    SiftError::Invariant {
        msg: format!("row {id} differs from its generator: {what} of leaf {leaf} element {j}"),
    }
}

fn same_value(
    def: &SiftColDef,
    got: &SiftColValueC,
    want: &SiftColValueC,
    id: u64,
    j: usize,
    exact: bool,
) -> Result<(), SiftError> {
    if got.isnull != want.isnull || got.overflow != want.overflow {
        return Err(differs("null or overflow flag", id, def.id, j));
    }
    if want.isnull {
        return Ok(());
    }
    if def.kind == SIFT_COLK_GROUP || def.store == SIFT_COLS_INT {
        if got.v as i64 != want.v as i64 {
            return Err(differs("integer", id, def.id, j));
        }
    } else if def.store == SIFT_COLS_STR {
        let same = got.len == want.len
            && unsafe {
                core::slice::from_raw_parts(got.as_str_ptr(), got.len as usize)
                    == core::slice::from_raw_parts(want.as_str_ptr(), want.len as usize)
            };
        if !same {
            return Err(differs("string", id, def.id, j));
        }
    } else {
        let gf = f64::from_bits(got.v as u64);
        let wf = f64::from_bits(want.v as u64);
        let ok = if exact {
            gf.to_bits() == wf.to_bits()
        } else {
            f8_key(gf) == f8_key(wf)
        };
        if !ok {
            return Err(differs("float", id, def.id, j));
        }
    }
    Ok(())
}

fn check_row(
    sc: *const SiftColSchema,
    seed: u64,
    got: &SiftColRowC,
    exact: bool,
) -> Result<u64, SiftError> {
    // SAFETY: `got->val[0]` is valid.
    let id = unsafe { (*got.val).v as u64 };
    let want = gen_row(sc, seed, id);
    let tid_eq = got.tid.bi_hi == want.tid.bi_hi
        && got.tid.bi_lo == want.tid.bi_lo
        && got.tid.ip_posid == want.tid.ip_posid;
    if got.ncols != NCOLS as c_int || !tid_eq {
        return Err(differs("tid", id, 0, 0));
    }
    // SAFETY: `sc->cols[..NCOLS]` is valid.
    let cols = unsafe { core::slice::from_raw_parts((*sc).cols, NCOLS) };
    for c in 0..NCOLS {
        let def = &cols[c];
        if def.parent < 0 {
            // SAFETY: `got.val[c]` is valid.
            same_value(def, unsafe { &*got.val.add(c) }, &want.val[c], id, 0, exact)?;
        } else {
            let p = &want.val[def.parent as usize];
            if !p.isnull {
                let n = p.v as i64 as usize;
                let ge = unsafe { *got.elem.add(c) };
                for j in 0..n {
                    same_value(def, unsafe { &*ge.add(j) }, &want.elems[c][j], id, j, exact)?;
                }
            }
        }
    }
    Ok(id)
}

fn is_wbuf(e: &SiftSegEntryC) -> bool {
    e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED
}

fn batch_dead(b: *const SiftColBatchC, r: u32) -> bool {
    // SAFETY: reads `b->dead` bitmap if present.
    let dead = unsafe { (*b).dead };
    !dead.is_null() && unsafe { ((*dead.add((r >> 6) as usize)) >> (r & 63)) & 1 != 0 }
}

/// Sets `small_rows` flag used by `gen_row`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_wbuf_set_small(small: bool) {
    SMALL_ROWS.store(small, Ordering::Relaxed);
}

/// Rust implementation of `sift_test_col_wbuf_append`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_wbuf_append(
    index: *mut c_void,
    sc: *const SiftColSchema,
    seed: u64,
    first: i64,
    n: i64,
    busy: bool,
    cbs: *const WbufTestCbs,
    crossed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `cbs`.
        let cb = unsafe { &*cbs };
        let mut hint: SiftCWbufHintC = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut crossed: i64 = 0;
        for id in first..(first + n) {
            let mut bufs: [c_int; 7] = [0; 7];
            let mut nbusy: c_int = 0;
            let mut owned = gen_row(sc, seed, id as u64);
            let row = owned.as_row();
            if busy {
                let rnd = unsafe { (cb.global_rand_u64)() };
                nbusy = unsafe { (cb.lock_busy)(index, &mut hint, rnd, bufs.as_mut_ptr()) };
            }
            let mut full = false;
            let st = host_try(|eb| unsafe {
                sift_rs_cwbuf_append(
                    index,
                    &mut hint,
                    sc,
                    &row,
                    INVALID_XID,
                    false,
                    &mut full,
                    eb,
                )
            });
            if nbusy > 0 {
                unsafe { (cb.unlock_busy)(bufs.as_ptr(), nbusy) };
            }
            st?;
            if full {
                crossed += 1;
            }
            host_try(|eb| unsafe { sift_cpg_check_interrupts(eb) })?;
        }
        unsafe { *crossed_out = crossed };
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_wbuf_torn` and `sift_test_col_wbuf_long`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_wbuf_special(
    index: *mut c_void,
    sc: *const SiftColSchema,
    is_long: bool,
    seed: u64,
    id: i64,
    fail_after: c_int,
    cbs: *const WbufTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        let mut hint: SiftCWbufHintC = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut full = false;
        if is_long {
            let mut owned = gen_row(sc, 1, 1);
            let big = vec![0u8; 300_000];
            owned.val[2] = unsafe { MaybeUninit::zeroed().assume_init() };
            owned.val[2].v = big.as_ptr() as usize;
            owned.val[2].len = 300_000;
            let row = owned.as_row();
            host_try(|eb| unsafe {
                sift_rs_cwbuf_append(
                    index,
                    &mut hint,
                    sc,
                    &row,
                    INVALID_XID,
                    false,
                    &mut full,
                    eb,
                )
            })?;
            drop(big);
            return Ok(());
        }
        if id % 1000 != 999 {
            return Err(SiftError::InvalidParam {
                msg: "only the rows with id % 1000 = 999 are big enough to be torn".into(),
            });
        }
        let mut owned = gen_row(sc, seed, id as u64);
        let row = owned.as_row();
        unsafe { (cb.set_fail_grow)(fail_after) };
        let res = host_try(|eb| unsafe {
            sift_rs_cwbuf_append(
                index,
                &mut hint,
                sc,
                &row,
                INVALID_XID,
                false,
                &mut full,
                eb,
            )
        });
        unsafe { (cb.set_fail_grow)(0) };
        res
    })
}

/// Rust implementation of `sift_test_col_wbuf_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_wbuf_rows(
    rsinfo: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    seed: u64,
    cbs: *const WbufTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _ = cbs;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if !is_wbuf(e) {
                continue;
            }
            let mut r: *mut SiftCWbufReaderC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cwbuf_open(index, e, sc, mcxt, &mut r, eb) })?;
            let step = (|| -> Result<(), SiftError> {
                loop {
                    let mut row = MaybeUninit::<SiftColRowC>::zeroed();
                    let mut deleted = false;
                    let mut more = false;
                    host_try(|eb| unsafe {
                        sift_rs_cwbuf_next(r, row.as_mut_ptr(), &mut deleted, &mut more, eb)
                    })?;
                    if !more {
                        break;
                    }
                    let id = check_row(sc, seed, unsafe { row.assume_init_ref() }, true)?;
                    wt_put(
                        rsinfo,
                        [e.seg_gen as usize, id as usize, usize::from(deleted)],
                        [false; 3],
                    )?;
                }
                Ok(())
            })();
            unsafe { sift_cwbuf_close(r) };
            step?;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_wbuf_batches`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_wbuf_batches(
    rsinfo: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    snap_ver: u32,
    seed: u64,
    shared: bool,
    dirver: i64,
    cbs: *const WbufTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _ = cbs;
        let ver = if dirver < 0 { snap_ver } else { dirver as u32 };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if !is_wbuf(e) {
                continue;
            }
            let mut nb: c_int = 0;
            let mut bs = ptr::null_mut();
            if shared {
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_batches_shared(
                        index,
                        e,
                        sc,
                        ver,
                        mcxt,
                        &mut nb,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut bs,
                        eb,
                    )
                })?;
            } else {
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_batches(index, e, sc, mcxt, &mut nb, ptr::null_mut(), &mut bs, eb)
                })?;
            }
            let mut prev_sb = 0u32;
            for k in 0..(nb.max(0) as usize) {
                let b = unsafe { *bs.add(k) };
                let sb = unsafe { (*b).sb };
                if k > 0 && sb <= prev_sb {
                    return Err(SiftError::Invariant {
                        msg: format!(
                            "batches of segment {} do not ascend by superblock",
                            e.seg_gen
                        ),
                    });
                }
                prev_sb = sb;
                let nrows = unsafe { (*b).nrows };
                let mut row = MaybeUninit::<SiftColRowC>::zeroed();
                for x in 0..nrows {
                    let kx = unsafe { *(*b).keys.add(x as usize) };
                    if x > 0 && kx <= unsafe { *(*b).keys.add((x - 1) as usize) } {
                        return Err(SiftError::Invariant {
                            msg: format!("keys of a batch of segment {} do not ascend", e.seg_gen),
                        });
                    }
                    let bsb = block_sb(key_block(kx));
                    if bsb != sb {
                        return Err(SiftError::Invariant {
                            msg: format!("a key of superblock {bsb} in a batch of superblock {sb}"),
                        });
                    }
                    if batch_dead(b, x) {
                        continue;
                    }
                    unsafe { sift_cbatch_row(b, x, row.as_mut_ptr()) };
                    let id = check_row(sc, seed, unsafe { row.assume_init_ref() }, false)?;
                    wt_put(
                        rsinfo,
                        [e.seg_gen as usize, sb as usize, id as usize],
                        [false; 3],
                    )?;
                }
            }
        }
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_wbuf_keyed`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_wbuf_keyed(
    rsinfo: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    snap_ver: u32,
    seed: u64,
    key_leaf: c_int,
    any_range: bool,
    lo: i64,
    hi: i64,
    cbs: *const WbufTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _ = cbs;
        let keys = SiftCWbufKeysC {
            leaf: key_leaf,
            lo,
            hi,
        };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if !is_wbuf(e) {
                continue;
            }
            let mut nb: c_int = 0;
            let mut partial = false;
            let mut bs = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_rs_cwbuf_batches_keys(
                    index,
                    e,
                    sc,
                    snap_ver,
                    if any_range { &keys } else { ptr::null() },
                    mcxt,
                    &mut nb,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut partial,
                    &mut bs,
                    eb,
                )
            })?;
            let mut row = MaybeUninit::<SiftColRowC>::zeroed();
            for k in 0..(nb.max(0) as usize) {
                let b = unsafe { *bs.add(k) };
                let nrows = unsafe { (*b).nrows };
                for x in 0..nrows {
                    if batch_dead(b, x) {
                        continue;
                    }
                    unsafe { sift_cbatch_row(b, x, row.as_mut_ptr()) };
                    let rr = unsafe { row.assume_init_ref() };
                    let id = check_row(sc, seed, rr, false)?;
                    let kv = unsafe { &*rr.val.add(key_leaf as usize) };
                    wt_put(
                        rsinfo,
                        [
                            e.seg_gen as usize,
                            id as usize,
                            kv.v,
                            usize::from(kv.overflow),
                            usize::from(partial),
                        ],
                        [false, false, kv.isnull, false, false],
                    )?;
                }
            }
        }
        Ok(())
    })
}

/// Rust implementation of `sift_test_col_wbuf_pages` and `sift_test_col_wbuf_segments`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_wbuf_inspect(
    rsinfo: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    want_pages: bool,
    cbs: *const WbufTestCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = unsafe { &*cbs };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if !is_wbuf(e) {
                continue;
            }
            if want_pages {
                let mut nb: c_int = 0;
                let blks = unsafe { (cb.lane_blocks)(index, e, &mut nb) };
                let keyed = u16::from(e.format) >= SIFT_COL_FORMAT_WBUFKEY;
                for k in 0..(nb.max(0) as usize) {
                    let blk = unsafe { *blks.add(k) };
                    let (mut nrecs, mut flags, mut kmin, mut kmax) = (0u16, 0u16, 0i64, 0i64);
                    unsafe {
                        (cb.page_head)(index, blk, &mut nrecs, &mut flags, &mut kmin, &mut kmax)
                    };
                    let leaf = if keyed {
                        (((flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT) as i32) - 1
                    } else {
                        -1
                    };
                    let k_null = !keyed || (flags & SIFT_WBUFPAGE_KEYS) == 0;
                    wt_put(
                        rsinfo,
                        [
                            e.seg_gen as usize,
                            blk as usize,
                            usize::from(nrecs),
                            usize::from(flags),
                            leaf as u32 as usize,
                            kmin as usize,
                            kmax as usize,
                        ],
                        [false, false, false, false, !keyed, k_null, k_null],
                    )?;
                }
                if !blks.is_null() {
                    unsafe { sift_cpg_pfree(blks.cast()) };
                }
            } else {
                let (mut nrows, mut npages, mut live) = (0u64, 0u64, 0u64);
                let mut next: c_int = 0;
                let mut ext_p: *mut c_void = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_summary(index, e, &mut nrows, &mut npages, eb)
                })?;
                host_try(|eb| unsafe { sift_rs_cwbuf_pages(index, e, &mut next, &mut ext_p, eb) })?;
                let mut blocks: i64 = 0;
                let ext = ext_p.cast::<SiftExtentC>();
                for k in 0..(next.max(0) as usize) {
                    blocks += i64::from(unsafe { (*ext.add(k)).nblocks });
                }
                host_try(|eb| unsafe { sift_rs_cwbuf_verify(index, e, sc, &mut live, eb) })?;
                let lanes = unsafe { (cb.lanes_used)(index, e) };
                let kname = if e.kind == SIFT_SEG_WBUF_OPEN {
                    "active"
                } else if e.kind == SIFT_SEG_WBUF_SEALED {
                    "sealed"
                } else {
                    "immutable"
                };
                let mut kd = 0usize;
                host_try(|eb| unsafe {
                    sift_cpg_cstr_to_text(
                        kname.as_ptr().cast::<c_char>(),
                        kname.len() as c_int,
                        &mut kd,
                        eb,
                    )
                })?;
                wt_put(
                    rsinfo,
                    [
                        e.seg_gen as usize,
                        kd,
                        nrows as usize,
                        npages as usize,
                        live as usize,
                        blocks as usize,
                        lanes as u32 as usize,
                    ],
                    [false; 7],
                )?;
            }
        }
        Ok(())
    })
}

unsafe extern "C" fn dead_every_cb(tid: *const CItemPointerData, state: *mut c_void) -> bool {
    // SAFETY: `tid` and `state` (`*const i32`) are valid.
    let modulus = unsafe { *state.cast::<i32>() } as u64;
    id_of(unsafe { &*tid }) % modulus == 0
}

/// Rust implementation of `sift_test_col_wbuf_delete` loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_wbuf_delete(
    index: *mut c_void,
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    modulus: i32,
    stats: *mut c_void,
    removed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut m = modulus;
        let mut removed: i64 = 0;
        let cb_ptr = dead_every_cb as *const () as *const c_void;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if !is_wbuf(e) {
                continue;
            }
            let mut r: i64 = 0;
            host_try(|eb| unsafe {
                sift_rs_cwbuf_bulkdelete(
                    index,
                    e,
                    cb_ptr,
                    (&mut m as *mut i32).cast(),
                    stats,
                    &mut r,
                    eb,
                )
            })?;
            removed += r;
        }
        unsafe { *removed_out = removed };
        Ok(())
    })
}
