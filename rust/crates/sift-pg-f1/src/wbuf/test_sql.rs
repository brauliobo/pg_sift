use crate::col::pg_prim::{sift_cpg_check_interrupts, sift_cpg_cstr_to_text, sift_cpg_pfree};
use crate::common::host_out;
use crate::core::batch::SiftColRowC;
use crate::core::batch_copy::sift_cbatch_row;
use crate::core::{SIFT_COL_DICT_MAX_ENTRY, SiftColBatchC};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::batches::{
    SiftRsCwbufBatchesKeysArgs, SiftRsCwbufBatchesSharedArgs, sift_rs_cwbuf_batches,
    sift_rs_cwbuf_batches_keys, sift_rs_cwbuf_batches_shared,
};
use crate::wbuf::core_wbuf::sift_rs_cwbuf_append;
use crate::wbuf::lookup::{
    sift_rs_cwbuf_bulkdelete, sift_rs_cwbuf_pages, sift_rs_cwbuf_summary, sift_rs_cwbuf_verify,
};
use crate::wbuf::read::{sift_cwbuf_close, sift_rs_cwbuf_next, sift_rs_cwbuf_open};
use crate::wbuf::{
    SIFT_COL_FORMAT_WBUFKEY, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SIFT_WBUFPAGE_KEYS,
    SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT, SiftCWbufHintC, SiftCWbufKeysC,
    SiftSegEntryC, block_sb, key_block,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_XID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const TEST_ROW_COLUMNS: usize = 10;
const ID_BITS: u32 = 24;
const ID_MASK: u64 = (1u64 << ID_BITS) - 1;
const ID_MUL: u64 = 0x9E37_79B1;
const TEST_ROW_WORDS: [&[u8]; 7] = [
    b"open",
    b"paid",
    b"shipped",
    b"returned",
    b"grocery",
    b"toys",
    b"garden",
];
static SMALL_ROWS: AtomicBool = AtomicBool::new(false);
use crate::common::put_row;
use sift_abi::ffi::CSiftExtent;
pub use sift_pg_col::host::types::WbufTestCbs;
unsafe extern "C" {
    fn pg_prng_seed(state: *mut Prng, seed: u64);
    fn pg_prng_uint64(state: *mut Prng) -> u64;
    fn pg_prng_bool(state: *mut Prng) -> bool;
    fn pg_prng_double(state: *mut Prng) -> f64;
}
#[inline]
unsafe fn pg_prng_uint64_range(state: *mut Prng, rmin: u64, rmax: u64) -> u64 {
    unsafe { crate::pg::externs::pg_prng_uint64_range(state.cast(), rmin, rmax) }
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
    val: [SiftColValueC; TEST_ROW_COLUMNS],
    elems: [Vec<SiftColValueC>; TEST_ROW_COLUMNS],
    elem_ptrs: [*mut SiftColValueC; TEST_ROW_COLUMNS],
    _strings: Vec<Vec<u8>>,
    tid: CItemPointerData,
}
impl OwnedTestRow {
    fn as_row(&mut self) -> SiftColRowC {
        for c in 0..TEST_ROW_COLUMNS {
            self.elem_ptrs[c] = if self.elems[c].is_empty() {
                ptr::null_mut()
            } else {
                self.elems[c].as_mut_ptr()
            };
        }
        SiftColRowC {
            tid: self.tid,
            ncols: TEST_ROW_COLUMNS as i32,
            val: self.val.as_mut_ptr(),
            elem: self.elem_ptrs.as_mut_ptr(),
        }
    }
}
fn gen_str(st: &mut Prng, strings: &mut Vec<Vec<u8>>, v: &mut SiftColValueC, vocab: bool) {
    let r = st.range(0, 99);
    if vocab && r < 80 {
        let w = TEST_ROW_WORDS[st.range(0, (TEST_ROW_WORDS.len() - 1) as u64) as usize];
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
    *v = FromZeros::new_zeroed();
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
fn gen_row(sc: &SiftColSchema, seed: u64, id: u64) -> OwnedTestRow {
    unsafe {
        let mut st = Prng::seed(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(id));
        let mut val: [SiftColValueC; TEST_ROW_COLUMNS] = FromZeros::new_zeroed();
        let mut elems: [Vec<SiftColValueC>; TEST_ROW_COLUMNS] =
            core::array::from_fn(|_| Vec::new());
        let mut strings = Vec::new();
        let cols = core::slice::from_raw_parts(sc.cols, TEST_ROW_COLUMNS);
        for c in 1..TEST_ROW_COLUMNS {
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
            for c in 6..TEST_ROW_COLUMNS {
                elems[c].resize(nitems, FromZeros::new_zeroed());
                for j in 0..nitems {
                    gen_value(&mut st, &cols[c], &mut strings, &mut elems[c][j]);
                }
            }
        }
        OwnedTestRow {
            val,
            elems,
            elem_ptrs: [ptr::null_mut(); TEST_ROW_COLUMNS],
            _strings: strings,
            tid: tid_of(id),
        }
    }
}
fn differs(what: &str, id: u64, leaf: i16, j: usize) -> SiftError {
    SiftError::invariant(format!(
        "row {id} differs from its generator: {what} of leaf {leaf} element {j}"
    ))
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
    unsafe {
        let id = (*got.val).v as u64;
        let want = gen_row(&*(sc), seed, id);
        let tid_eq = got.tid.bi_hi == want.tid.bi_hi
            && got.tid.bi_lo == want.tid.bi_lo
            && got.tid.ip_posid == want.tid.ip_posid;
        if got.ncols != TEST_ROW_COLUMNS as i32 || !tid_eq {
            return Err(differs("tid", id, 0, 0));
        }
        let cols = core::slice::from_raw_parts((*sc).cols, TEST_ROW_COLUMNS);
        for c in 0..TEST_ROW_COLUMNS {
            let def = &cols[c];
            if def.parent < 0 {
                same_value(def, &*got.val.add(c), &want.val[c], id, 0, exact)?;
            } else {
                let p = &want.val[def.parent as usize];
                if !p.isnull {
                    let n = p.v as i64 as usize;
                    let ge = *got.elem.add(c);
                    for j in 0..n {
                        same_value(def, &*ge.add(j), &want.elems[c][j], id, j, exact)?;
                    }
                }
            }
        }
        Ok(id)
    }
}
fn is_wbuf(e: &SiftSegEntryC) -> bool {
    e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED
}
fn batch_dead(b: &SiftColBatchC, r: u32) -> bool {
    let dead = b.dead;
    !dead.is_null() && unsafe { ((*dead.add((r >> 6) as usize)) >> (r & 63)) & 1 != 0 }
}
pub fn sift_rs_test_wbuf_set_small(small: bool) {
    SMALL_ROWS.store(small, Ordering::Relaxed);
}
#[derive(Debug)]
pub struct SiftRsTestWbufAppendArgs {
    pub index: *mut HostRel,
    pub sc: *const SiftColSchema,
    pub seed: u64,
    pub first: i64,
    pub n: i64,
    pub busy: bool,
    pub cbs: *const WbufTestCbs,
    pub crossed_out: *mut i64,
}
pub unsafe fn sift_rs_test_wbuf_append(
    SiftRsTestWbufAppendArgs {
        index,
        sc,
        seed,
        first,
        n,
        busy,
        cbs,
        crossed_out,
    }: SiftRsTestWbufAppendArgs,
) -> Result<(), SiftError> {
    unsafe {
        let cb = &*cbs;
        let mut hint: SiftCWbufHintC = FromZeros::new_zeroed();
        let mut crossed = 0i64;
        for id in first..(first + n) {
            let mut bufs: [c_int; 7] = [0; 7];
            let mut nbusy: c_int = 0;
            let mut owned = gen_row(&*(sc), seed, id as u64);
            let row = owned.as_row();
            if busy {
                let rnd = (cb.global_rand_u64)();
                nbusy = (cb.lock_busy)(index, &mut hint, rnd, bufs.as_mut_ptr());
            }
            let mut full = false;
            let st =
                sift_rs_cwbuf_append(index, &mut hint, sc, &row, INVALID_XID, false, &mut full);
            if nbusy > 0 {
                (cb.unlock_busy)(bufs.as_ptr(), nbusy);
            }
            st?;
            if full {
                crossed += 1;
            }
            host_result!(sift_cpg_check_interrupts())?;
        }
        *crossed_out = crossed;
        Ok(())
    }
}
pub unsafe fn sift_rs_test_wbuf_special(
    index: *mut HostRel,
    sc: *const SiftColSchema,
    is_long: bool,
    seed: u64,
    id: i64,
    fail_after: c_int,
    cbs: *const WbufTestCbs,
) -> Result<(), SiftError> {
    unsafe {
        let cb = &*cbs;
        let mut hint: SiftCWbufHintC = FromZeros::new_zeroed();
        let mut full = false;
        if is_long {
            let mut owned = gen_row(&*(sc), 1, 1);
            let big = vec![0u8; 300_000];
            owned.val[2] = FromZeros::new_zeroed();
            owned.val[2].v = big.as_ptr() as usize;
            owned.val[2].len = 300_000;
            let row = owned.as_row();
            (sift_rs_cwbuf_append(index, &mut hint, sc, &row, INVALID_XID, false, &mut full))?;
            drop(big);
            return Ok(());
        }
        if id % 1000 != 999 {
            return Err(SiftError::invalid(
                "only the rows with id % 1000 = 999 are big enough to be torn",
            ));
        }
        let mut owned = gen_row(&*(sc), seed, id as u64);
        let row = owned.as_row();
        (cb.set_fail_grow)(fail_after);
        let res = sift_rs_cwbuf_append(index, &mut hint, sc, &row, INVALID_XID, false, &mut full);
        (cb.set_fail_grow)(0);
        res
    }
}
#[derive(Debug)]
pub struct SiftRsTestWbufRowsArgs {
    pub rsinfo: *mut c_void,
    pub index: *mut HostRel,
    pub sc: *const SiftColSchema,
    pub mcxt: *mut HostMemCtx,
    pub segs: *const SiftSegEntryC,
    pub nsegs: c_int,
    pub seed: u64,
    pub cbs: *const WbufTestCbs,
}
pub unsafe fn sift_rs_test_wbuf_rows(
    SiftRsTestWbufRowsArgs {
        rsinfo,
        index,
        sc,
        mcxt,
        segs,
        nsegs,
        seed,
        cbs,
    }: SiftRsTestWbufRowsArgs,
) -> Result<(), SiftError> {
    unsafe {
        let _ = cbs;
        for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
            if !is_wbuf(e) {
                continue;
            }
            let mut r = ptr::null_mut();
            (sift_rs_cwbuf_open(index, &*e, sc, mcxt, &mut r))?;
            let step = (|| -> Result<(), SiftError> {
                loop {
                    let mut row = SiftColRowC::default();
                    let (mut deleted, mut more) = (false, false);
                    (sift_rs_cwbuf_next(&mut *r, &mut row, &mut deleted, &mut more))?;
                    if !more {
                        break;
                    }
                    let id = check_row(sc, seed, &row, true)?;
                    put_row(
                        rsinfo.cast(),
                        [e.r#gen as usize, id as usize, usize::from(deleted)],
                        [false; 3],
                    )?;
                }
                Ok(())
            })();
            sift_cwbuf_close(r);
            step?;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsTestWbufBatchesArgs {
    pub rsinfo: *mut c_void,
    pub index: *mut HostRel,
    pub sc: *const SiftColSchema,
    pub mcxt: *mut HostMemCtx,
    pub segs: *const SiftSegEntryC,
    pub nsegs: c_int,
    pub snap_ver: u32,
    pub seed: u64,
    pub shared: bool,
    pub dirver: i64,
    pub cbs: *const WbufTestCbs,
}
pub unsafe fn sift_rs_test_wbuf_batches(
    SiftRsTestWbufBatchesArgs {
        rsinfo,
        index,
        sc,
        mcxt,
        segs,
        nsegs,
        snap_ver,
        seed,
        shared,
        dirver,
        cbs,
    }: SiftRsTestWbufBatchesArgs,
) -> Result<(), SiftError> {
    unsafe {
        let _ = cbs;
        let ver = if dirver < 0 { snap_ver } else { dirver as u32 };
        for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
            if !is_wbuf(e) {
                continue;
            }
            let mut nb: c_int = 0;
            let mut bs = ptr::null_mut();
            if shared {
                sift_rs_cwbuf_batches_shared(SiftRsCwbufBatchesSharedArgs {
                    index,
                    entry: &*e,
                    schema: sc,
                    dirver: ver,
                    mcxt,
                    n: &mut nb,
                    tok: ptr::null_mut(),
                    stamp: ptr::null_mut(),
                    out: &mut bs,
                })?;
            } else {
                sift_rs_cwbuf_batches(index, e, sc, mcxt, &mut nb, ptr::null_mut(), &mut bs)?;
            }
            let mut prev_sb = 0u32;
            for (k, &b) in sift_pg_base::guard::opt_slice(bs, nb.max(0) as usize)
                .iter()
                .enumerate()
            {
                let sb = (*b).sb;
                if k > 0 && sb <= prev_sb {
                    return Err(SiftError::invariant(format!(
                        "batches of segment {} do not ascend by superblock",
                        e.r#gen
                    )));
                }
                prev_sb = sb;
                let nrows = (*b).nrows;
                let mut row = SiftColRowC::default();
                for x in 0..nrows {
                    let kx = *(*b).keys.add(x as usize);
                    if x > 0 && kx <= *(*b).keys.add((x - 1) as usize) {
                        return Err(SiftError::invariant(format!(
                            "keys of a batch of segment {} do not ascend",
                            e.r#gen
                        )));
                    }
                    let bsb = block_sb(key_block(kx));
                    if bsb != sb {
                        return Err(SiftError::invariant(format!(
                            "a key of superblock {bsb} in a batch of superblock {sb}"
                        )));
                    }
                    if batch_dead(&*(b), x) {
                        continue;
                    }
                    sift_cbatch_row(b, x, &raw mut row);
                    let id = check_row(sc, seed, &row, false)?;
                    put_row(
                        rsinfo.cast(),
                        [e.r#gen as usize, sb as usize, id as usize],
                        [false; 3],
                    )?;
                }
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsTestWbufKeyedArgs {
    pub rsinfo: *mut c_void,
    pub index: *mut HostRel,
    pub sc: *const SiftColSchema,
    pub mcxt: *mut HostMemCtx,
    pub segs: *const SiftSegEntryC,
    pub nsegs: c_int,
    pub snap_ver: u32,
    pub seed: u64,
    pub key_leaf: c_int,
    pub any_range: bool,
    pub lo: i64,
    pub hi: i64,
    pub cbs: *const WbufTestCbs,
}
pub unsafe fn sift_rs_test_wbuf_keyed(
    SiftRsTestWbufKeyedArgs {
        rsinfo,
        index,
        sc,
        mcxt,
        segs,
        nsegs,
        snap_ver,
        seed,
        key_leaf,
        any_range,
        lo,
        hi,
        cbs,
    }: SiftRsTestWbufKeyedArgs,
) -> Result<(), SiftError> {
    unsafe {
        let _ = cbs;
        let keys = SiftCWbufKeysC {
            leaf: key_leaf,
            lo,
            hi,
        };
        for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
            if !is_wbuf(e) {
                continue;
            }
            let mut nb: c_int = 0;
            let (mut partial, mut bs) = (false, ptr::null_mut());
            (sift_rs_cwbuf_batches_keys(SiftRsCwbufBatchesKeysArgs {
                index,
                eref: &*e,
                schema: sc,
                dirver: snap_ver,
                keys: if any_range { &keys } else { ptr::null() },
                mcxt,
                n: &mut nb,
                tok: ptr::null_mut(),
                stamp: ptr::null_mut(),
                partial: &mut partial,
                out: &mut bs,
            }))?;
            let mut row = SiftColRowC::default();
            for &b in sift_pg_base::guard::opt_slice(bs, nb.max(0) as usize) {
                let nrows = (*b).nrows;
                for x in 0..nrows {
                    if batch_dead(&*(b), x) {
                        continue;
                    }
                    sift_cbatch_row(b, x, &raw mut row);
                    let rr = &row;
                    let id = check_row(sc, seed, rr, false)?;
                    let kv = &*rr.val.add(key_leaf as usize);
                    put_row(
                        rsinfo.cast(),
                        [
                            e.r#gen as usize,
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
    }
}
#[derive(Debug)]
pub struct SiftRsTestWbufInspectArgs {
    pub rsinfo: *mut c_void,
    pub index: *mut HostRel,
    pub sc: *const SiftColSchema,
    pub segs: *const SiftSegEntryC,
    pub nsegs: c_int,
    pub want_pages: bool,
    pub cbs: *const WbufTestCbs,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_test_wbuf_inspect(
    SiftRsTestWbufInspectArgs {
        rsinfo,
        index,
        sc,
        segs,
        nsegs,
        want_pages,
        cbs,
        err,
    }: SiftRsTestWbufInspectArgs,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let cb = &*cbs;
            for i in 0..(nsegs.max(0) as usize) {
                let e = &*segs.add(i);
                if !is_wbuf(e) {
                    continue;
                }
                if want_pages {
                    let mut nb: c_int = 0;
                    let blks = (cb.lane_blocks)(index, e, &mut nb);
                    let keyed = u16::from(e.format) >= SIFT_COL_FORMAT_WBUFKEY as u16;
                    for k in 0..(nb.max(0) as usize) {
                        let blk = *blks.add(k);
                        let (mut nrecs, mut flags, mut kmin, mut kmax) = (0u16, 0u16, 0i64, 0i64);
                        (cb.page_head)(index, blk, &mut nrecs, &mut flags, &mut kmin, &mut kmax);
                        let leaf = if keyed {
                            (((flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT) as i32)
                                - 1
                        } else {
                            -1
                        };
                        let k_null = !keyed || (flags & SIFT_WBUFPAGE_KEYS) == 0;
                        put_row(
                            rsinfo.cast(),
                            [
                                e.r#gen as usize,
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
                        sift_cpg_pfree(blks.cast());
                    }
                } else {
                    let (mut nrows, mut npages, mut live) = (0u64, 0u64, 0u64);
                    let mut next: c_int = 0;
                    let mut ext_p = ptr::null_mut();
                    (sift_rs_cwbuf_summary(index, e, &mut nrows, &mut npages))?;
                    (sift_rs_cwbuf_pages(index, e, &mut next, &mut ext_p))?;
                    let mut blocks = 0i64;
                    let ext = ext_p.cast::<CSiftExtent>();
                    for k in 0..(next.max(0) as usize) {
                        blocks += i64::from((*ext.add(k)).nblocks);
                    }
                    (sift_rs_cwbuf_verify(index, e, sc, &mut live))?;
                    let lanes = (cb.lanes_used)(index, e);
                    let kname = if e.kind == SIFT_SEG_WBUF_OPEN {
                        "active"
                    } else if e.kind == SIFT_SEG_WBUF_SEALED {
                        "sealed"
                    } else {
                        "immutable"
                    };
                    let kd = host_out(0usize, |output, err| {
                        sift_cpg_cstr_to_text(
                            kname.as_ptr().cast::<c_char>(),
                            kname.len() as i32,
                            output,
                            err,
                        )
                    })?;
                    put_row(
                        rsinfo.cast(),
                        [
                            e.r#gen as usize,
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
        };
        crate::guard::run_ffi(err, _f)
    }
}
unsafe extern "C" fn dead_every_cb(tid: *mut CItemPointerData, state: *mut c_void) -> bool {
    unsafe {
        let modulus = (*state.cast::<i32>()) as u64;
        id_of(&*tid) % modulus == 0
    }
}
pub unsafe fn sift_rs_test_wbuf_delete(
    index: *mut HostRel,
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    modulus: i32,
    stats: *mut c_void,
    removed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let (mut m, mut removed) = (modulus, 0i64);
            for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
                if !is_wbuf(e) {
                    continue;
                }
                let r: i64 = host_out(0, |output, err| {
                    sift_rs_cwbuf_bulkdelete(
                        index,
                        e,
                        dead_every_cb,
                        (&raw mut m).cast(),
                        stats.cast(),
                        output,
                        &mut *err,
                    )
                })?;
                removed += r;
            }
            *removed_out = removed;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
