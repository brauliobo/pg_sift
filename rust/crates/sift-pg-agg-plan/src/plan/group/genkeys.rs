use crate::plan::fields::pg_safe_fns;
use crate::plan::node::datum::{
    CSiftBatchIter, datum_numeric_nan_res, native_datum_res, toast_raw_size, vec_cell_size, vec_nan_at,
};
use crate::plan::node::{
    INT8OID, SAGG_C_TEXT, SIFT_AGG_MAX_KEYS, SIFT_AGG_SCALE_DATUM, SIFT_VEC_ALIGN, SIFT_VEC_LEN, SIFT_VEC_PAD,
    SIFT_VEC_WORDS, SVD_EXTRACT, SVEC_DATUM, SVEC_DICT32, SVEC_I64, SVEC_NUM256, SVEC_STRVIEW, agg_class, base_type,
    ca, pg_mcxt_create, rs_out, rs_void, text_bytes_equal,
};
use crate::plan::spill::ht::RsGenKey;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_agg_vexpr::agg_root::{genkeys_presize_target, genkeys_raw_probe_step};
use sift_agg_vexpr::datum::{agg_type_is_generic, next_dict_epoch};
use sift_host::SiftError;
use sift_ht::hash::hash_bytes;
use sift_pg_agg_abi::acc::CSiftHugeBytes;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::externs::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::pg::{
    McxtRef,
    borrow::{PgRef, PgRefOpt},
};
use sift_pg_base::zero::FromZeros;
use sift_plan_ir::rawkey::RawKeysCore;
/* ---- SiftAggGenKeys (opaque to C) ---- */
const N_VEC_TYPES: usize = (SVEC_NUM256 as usize) + 1;
pub struct RsAggGenKeys {
    spec: CSiftAggSpec,
    key_cols: [CSiftAggCol; SIFT_AGG_MAX_KEYS],
    scratch: *mut sift_abi::HostMemCtx,
    owned: *mut sift_abi::handles::SiftRsOwned,
    nkeys: usize,
    agen: [*mut RsGenKey<'static>; SIFT_AGG_MAX_KEYS],
    raw: [[Option<RawKeysCore>; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_scale: [[i32; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_probes: [[u16; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_misses: [[u16; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_bypass: [[bool; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
    raw_presize: u32,
    nan_code: [u32; SIFT_AGG_MAX_KEYS],
    dict_cap: u32,
    epoch: u32,
    dict_seen: Vec<u32>,
    dict_code: Vec<u32>,
    typid: [u32; SIFT_AGG_MAX_KEYS],
    scale: [i32; SIFT_AGG_MAX_KEYS],
    typlen: [i16; SIFT_AGG_MAX_KEYS],
    typbyval: [bool; SIFT_AGG_MAX_KEYS],
    codes: [*mut i64; SIFT_AGG_MAX_KEYS],
    valid: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_MAX_KEYS],
    vec: [CSiftVec; SIFT_AGG_MAX_KEYS],
    out: [*const CSiftVec; SIFT_AGG_MAX_KEYS],
}
impl RsAggGenKeys {
    pub fn key_count(&self) -> usize {
        self.nkeys
    }
    // Each populated slot owns a distinct key in the group context until teardown.
    fn key_at(&self, i: usize) -> Option<&RsGenKey<'_>> {
        unsafe { self.agen.get(i)?.as_ref() }
    }
    fn key(&self, i: usize) -> Result<&RsGenKey<'_>, SiftError> {
        self.key_at(i).ok_or_else(|| SiftError::invariant("missing generic key"))
    }
    fn key_at_mut(&mut self, i: usize) -> Option<&mut RsGenKey<'static>> {
        unsafe { self.agen.get_mut(i)?.as_mut() }
    }
    fn key_mut(&mut self, i: usize) -> Result<&mut RsGenKey<'static>, SiftError> {
        self.key_at_mut(i).ok_or_else(|| SiftError::invariant("missing generic key"))
    }
}
impl core::fmt::Debug for RsAggGenKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsAggGenKeys").field("nkeys", &self.nkeys).finish()
    }
}
pg_safe_fns! {
    fn key_datum_image<'a>(g: &RsAggGenKeys, k: usize, datum: &'a [u8; size_of::<usize>()]) -> Option<&'a [u8]> => {
        if g.typbyval[k] {
            return Some(datum);
        }
        let p = usize::from_ne_bytes(*datum) as *const u8;
        if g.typlen[k] > 0 {
            return Some(crate::guard::opt_slice(p, g.typlen[k] as usize));
        }
        if g.typlen[k] == -2 {
            return Some(sift_pg_base::cstr::cstr_bytes(p.cast::<c_char>()));
        }
        let b0 = *p;
        let is_1b = (b0 & 0x01) != 0;
        let is_1b_e = b0 == 0x01;
        let is_4b_c = (b0 & 0x03) == 0x02;
        if is_1b_e || is_4b_c {
            return None;
        }
        if is_1b {
            let sz = usize::from(b0 >> 1);
            return Some(&crate::guard::opt_slice(p, sz)[1..]);
        }
        let hdr = ptr::read_unaligned(p.cast::<u32>());
        let sz = (hdr >> 2) as usize;
        Some(&crate::guard::opt_slice(p, sz)[4..])
    };
    fn key_raw_bytes<'a>(g: &RsAggGenKeys, k: usize, v: &'a CSiftVec, r: u16) -> Option<&'a [u8]> => {
        let idx = usize::from(r);
        if v.ty() == SVEC_DATUM {
            return key_datum_image(g, k, &crate::guard::opt_slice(v.data_mut_ptr().cast::<[u8; size_of::<usize>()]>(), idx + 1)[idx]);
        }
        if v.ty() == SVEC_STRVIEW {
            let sv = &crate::guard::opt_slice(v.data_mut_ptr().cast::<CSiftStrView>(), idx + 1)[idx];
            return Some(sv.as_bytes());
        }
        if v.ty() == SVEC_DICT32 {
            let d = &*v.dict_ptr().cast::<CSiftGranuleDict>();
            let c = crate::guard::opt_slice(v.data_mut_ptr().cast::<u32>(), idx + 1)[idx] as usize;
            return Some(sift_pg_agg_exec::views::DictView::new(d).entry(c));
        }
        let sz = vec_cell_size(v.ty()) as usize;
        Some(&crate::guard::opt_slice(v.data_mut_ptr().cast::<u8>(), (idx + 1) * sz)[idx * sz..])
    };
    fn key_native_code(g: &mut RsAggGenKeys, k: usize, v: &CSiftVec, r: u16, insert: bool) -> Result<u32, SiftError> => {
        let scale = if g.scale[k] == i32::from(SIFT_AGG_SCALE_DATUM) { i32::from(v.scale) } else { g.scale[k] };
        let vt = v.ty() as usize;
        let Some(bytes) = key_raw_bytes(g, k, v, r) else {
            let d = crate::guard::opt_slice(v.data_mut_ptr().cast::<usize>(), usize::from(r) + 1)[usize::from(r)];
            let gk = g.key_mut(k)?;
            return if insert { gk.intern(d) } else { gk.find(d) };
        };
        if !insert {
            let d = native_datum_res(v, r, g.typid[k], scale)?;
            return g.key(k)?.find(d);
        }
        if g.raw_bypass[k][vt] && g.raw_scale[k][vt] == scale {
            let d = native_datum_res(v, r, g.typid[k], scale)?;
            return g.key_mut(k)?.intern(d);
        }
        if g.raw[k][vt].is_none() {
            let mut core = RawKeysCore::new();
            if g.raw_presize > 0 {
                core.presize(g.raw_presize);
            }
            g.raw[k][vt] = Some(core);
            g.raw_probes[k][vt] = 0;
            g.raw_misses[k][vt] = 0;
        } else if g.raw_scale[k][vt] != scale {
            if let Some(rk) = g.raw[k][vt].as_mut() {
                rk.reset();
            }
            g.raw_probes[k][vt] = 0;
            g.raw_misses[k][vt] = 0;
        }
        g.raw_bypass[k][vt] = false;
        g.raw_scale[k][vt] = scale;

        let slot_code = {
            let rk = g.raw[k][vt].as_mut().ok_or_else(|| SiftError::invariant("raw key interner missing"))?;
            let entry = rk.code_mut(bytes, hash_bytes).map_err(|_| {
                SiftError::limit(
                    "an aggregate key column has more distinct raw values than one interner holds",
                    "Group by fewer keys, or run the statement with sift.enable_agg = off.",
                )
            })?;
            *entry
        };
        let was_miss = slot_code == 0;
        let code = if was_miss {
            let d = native_datum_res(v, r, g.typid[k], scale)?;
            let c = g.key_mut(k)?.intern(d)?;
            let rk = g.raw[k][vt].as_mut().ok_or_else(|| SiftError::invariant("raw key interner missing"))?;
            if let Ok(entry) = rk.code_mut(bytes, hash_bytes) {
                *entry = c;
            }
            c
        } else {
            slot_code
        };
        if genkeys_raw_probe_step(&mut g.raw_probes[k][vt], &mut g.raw_misses[k][vt], was_miss) {
            g.raw[k][vt] = None;
            g.raw_bypass[k][vt] = true;
        }
        Ok(code)
    };
    fn key_row_code(g: &mut RsAggGenKeys, k: usize, v: &CSiftVec, r: u16, insert: bool) -> Result<u32, SiftError> => {
        if vec_nan_at(v, usize::from(r)) {
            if insert && g.nan_code[k] == 0 {
                let nan = datum_numeric_nan_res()?;
                g.nan_code[k] = g.key_mut(k)?.intern(nan)?;
            }
            return Ok(g.nan_code[k]);
        }
        if v.ty() == SVEC_DICT32 {
            let c = crate::guard::opt_slice(v.data_mut_ptr().cast::<u32>(), usize::from(r) + 1)[usize::from(r)] as usize;
            if g.dict_seen[c] != g.epoch {
                g.dict_code[c] = key_native_code(g, k, v, r, insert)?;
                g.dict_seen[c] = g.epoch;
            }
            return Ok(g.dict_code[c]);
        }
        key_native_code(g, k, v, r, insert)
    };
    pub fn genkeys_new_res<'pg>(
        memory: McxtRef<'pg>,
        spec: &'pg CSiftAggSpec,
        code_text: bool,
    ) -> Result<Option<PgRef<'pg, RsAggGenKeys>>, SiftError> => {
        let cx = memory.as_ptr();
        let nkeys = spec.keys.len();
        let mut g: Option<Box<RsAggGenKeys>> = None;
        let keys = &*spec.keys;
        for (i, col) in keys.iter().enumerate() {
            let b = base_type(col.typid)?;
            let text_by_coll =
                agg_class(b) == (SAGG_C_TEXT as i32) && col.collid != 0 && !text_bytes_equal(col.collid)?;
            let is_gen = (agg_type_is_generic(b, agg_class(b)) || text_by_coll)
                && !(col.derive > 0 && spec.derive[(col.derive - 1) as usize].kind == SVD_EXTRACT);
            if !is_gen && !(code_text && agg_class(col.typid) == (SAGG_C_TEXT as i32)) {
                continue;
            }
            if g.is_none() {
                let scratch =
                    pg_mcxt_create(0, cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift agg generic key values")?
                        .as_ptr();
                let mut key_cols: [CSiftAggCol; SIFT_AGG_MAX_KEYS] = FromZeros::new_zeroed();
                key_cols[..nkeys].copy_from_slice(keys);
                let empty_vec = EMPTY_KEY_VECTOR;
                g = Some(Box::new(RsAggGenKeys {
                    spec: *spec,
                    key_cols,
                    scratch,
                    owned: ptr::null_mut(),
                    nkeys,
                    agen: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
                    raw: core::array::from_fn(|_| core::array::from_fn(|_| None)),
                    raw_scale: [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                    raw_probes: [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                    raw_misses: [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                    raw_bypass: [[false; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS],
                    raw_presize: 0,
                    nan_code: [0; SIFT_AGG_MAX_KEYS],
                    dict_cap: 0,
                    epoch: 0,
                    dict_seen: Vec::new(),
                    dict_code: Vec::new(),
                    typid: [0; SIFT_AGG_MAX_KEYS],
                    scale: [0; SIFT_AGG_MAX_KEYS],
                    typlen: [0; SIFT_AGG_MAX_KEYS],
                    typbyval: [false; SIFT_AGG_MAX_KEYS],
                    codes: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
                    valid: [[0; SIFT_VEC_WORDS]; SIFT_AGG_MAX_KEYS],
                    vec: [empty_vec; SIFT_AGG_MAX_KEYS],
                    out: [ptr::null(); SIFT_AGG_MAX_KEYS],
                }));
            }
            let gk = g.as_mut().ok_or_else(|| SiftError::invariant("genkeys state missing"))?;
            gk.typid[i] = b;
            gk.scale[i] = i32::from(col.scale);
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null genkeys context"))?;
            gk.agen[i] = RsGenKey::new(cx_r, b, col.collid)?.as_ptr().cast();
            let tc = ca::type_info(b, None)?;
            gk.typlen[i] = tc.index0 as i16;
            gk.typbyval[i] = tc.flag2;
            gk.codes[i] = crate::plan::node::direct::alloc_aligned(
                PgRef::from_raw(cx.cast()),
                SIFT_VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
            )?
            .cast::<i64>();
            gk.key_cols[i].typid = INT8OID;
            gk.key_cols[i].scale = 0;
            gk.key_cols[i].collid = 0;
        }
        let Some(gk) = g else {
            return Ok(None);
        };
        let (raw, owned) = sift_pg_base::pg::mcxt::pg_own_box(cx, *gk)?;
        let state = &mut *raw;
        state.spec.keys = sift_pg_base::abi::counted::CountedArray::from_raw(state.key_cols.as_ptr(), state.nkeys)?;
        state.owned = owned;
        Ok(PgRef::from_raw(raw))
    };
    pub(super) fn genkeys_presize_res(g: &mut RsAggGenKeys, est: u64, budget: u64) => {
        let keys = &mut g.agen[..g.nkeys];
        let ng = keys.iter().filter(|p| !p.is_null()).count();
        let target = genkeys_presize_target(est, budget, ng as i32);
        if target != 0 {
            g.raw_presize = target;
            for key in keys.iter_mut().filter_map(|p| p.as_mut()) {
                key.presize(target);
            }
        }
    };
    pub fn genkeys_apply_res<'a>(
        g: &'a mut RsAggGenKeys,
        bs: &CSiftBatchSel,
        keyvec: &'a [Option<&'a CSiftVec>],
        insert: bool,
    ) -> Result<&'a [Option<&'a CSiftVec>], SiftError> => {
        let nwords = usize::from(bs.n_raw).div_ceil(64);
        for (i, &key) in keyvec[..g.nkeys].iter().enumerate() {
            g.out[i] = key.map_or(ptr::null(), ptr::from_ref);
            if g.agen[i].is_null() {
                continue;
            }
            let v = key.ok_or_else(|| SiftError::invalid("missing generic key column"))?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.scratch);
            let res: Result<(), SiftError> = (|| {
                if v.ty() == SVEC_DICT32 {
                    let dn = (*v.dict_ptr().cast::<CSiftGranuleDict>()).n;
                    if dn > g.dict_cap {
                        g.dict_cap = dn.max(g.dict_cap.saturating_mul(2));
                        g.dict_seen.resize(g.dict_cap as usize, 0);
                        g.dict_seen.fill(0);
                        g.dict_code.resize(g.dict_cap as usize, 0);
                        g.epoch = 0;
                    }
                    let (next_ep, zero) = next_dict_epoch(g.epoch);
                    g.epoch = next_ep;
                    if zero && g.dict_cap > 0 {
                        g.dict_seen.fill(0);
                    }
                }
                g.valid[i].fill(0);
                for w in 0..nwords {
                    let mut bits = bs.mask[w];
                    while bits != 0 {
                        let r = (w * 64 + bits.trailing_zeros() as usize) as u16;
                        bits &= bits - 1;
                        if !vec_nan_at(v, usize::from(r)) && !v.valid_at(usize::from(r)) {
                            continue;
                        }
                        let code = key_row_code(g, i, v, r, insert)?;
                        crate::guard::opt_slice_mut(g.codes[i], usize::from(bs.n_raw))[usize::from(r)] = i64::from(code);
                        g.valid[i][usize::from(r) >> 6] |= 1u64 << (r & 63);
                    }
                }
                Ok(())
            })();
            drop(_old_mcxt);
            res?;
            g.vec[i] = CSiftVec::from_parts(CSiftVecParts {
                data: g.codes[i].cast(),
                valid: g.valid[i].as_mut_ptr(),
                sel: ptr::null_mut(),
                len: bs.n_raw,
                all_valid: false,
                dense: true,
                r#type: SVEC_I64,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            })?;
            g.out[i] = &raw const g.vec[i];
        }
        sift_r3_mcxt_reset(g.scratch);
        Ok(crate::guard::opt_slice(g.out.as_ptr().cast(), g.nkeys))
    };
    pub fn sift_agg_genkeys_vec_hash(g: &RsAggGenKeys, k: c_int, v: &CSiftVec, r: u16) -> u32 => {
        let ki = k as usize;
        let idx = usize::from(r);
        if ki >= g.nkeys || idx >= usize::from(v.len()) {
            return 0;
        }
        if vec_nan_at(v, idx) {
            if g.nan_code[ki] != 0 {
                return rs_out(|| Ok(g.key(ki)?.table().code_hash(g.nan_code[ki])));
            }
            return with_scratch(g.scratch_ctx(), || datum_numeric_nan_res().and_then(|d| g.key(ki)?.value_hash(d)));
        }
        let code = crate::guard::opt_slice(g.codes[ki], idx + 1)[idx];
        if code != 0 {
            return rs_out(|| Ok(g.key(ki)?.table().code_hash(code as u32)));
        }
        let scale = if g.scale[ki] == i32::from(SIFT_AGG_SCALE_DATUM) { i32::from(v.scale) } else { g.scale[ki] };
        with_scratch(g.scratch_ctx(), || native_datum_res(v, r, g.typid[ki], scale).and_then(|d| g.key(ki)?.value_hash(d)))
    };
    fn batch_iter_next(it: &mut CSiftBatchIter) -> Option<u32> => {
        let bs = &*it.bs;
        if bs.has_sel {
            if it.i >= u32::from(bs.n_active) {
                return None;
            }
            let r = u32::from(bs.sel[it.i as usize]);
            it.i += 1;
            return Some(r);
        }
        if bs.all_active {
            if it.i >= u32::from(bs.n_raw) {
                return None;
            }
            let r = it.i;
            it.i += 1;
            return Some(r);
        }
        let nw = u32::from(bs.n_raw).div_ceil(64);
        while it.bits == 0 {
            it.word += 1;
            if it.word >= nw {
                return None;
            }
            it.bits = bs.mask[it.word as usize];
        }
        let r = it.word * 64 + it.bits.trailing_zeros();
        it.bits &= it.bits - 1;
        Some(r)
    };
    pub fn genkeys_slice_res(
        g: &RsAggGenKeys,
        bs: &CSiftBatchSel,
        keyvec: &[Option<&CSiftVec>],
        cap: u64,
        it: &mut CSiftBatchIter,
        out: &mut CSiftBatchSel,
    ) -> Result<bool, SiftError> => {
        out.mask.fill(0);
        out.n_raw = bs.n_raw;
        out.n_active = 0;
        out.all_active = false;
        out.has_sel = false;
        let mut bytes = 0u64;
        while out.n_active == 0 || bytes < cap {
            let saved = *it;
            let Some(r) = batch_iter_next(it) else {
                break;
            };
            let mut row_bytes = 0u64;
            for k in 0..g.nkeys {
                if g.agen[k].is_null() {
                    continue;
                }
                let v = keyvec[k].ok_or_else(|| SiftError::invalid("missing generic key column"))?;
                if !v.valid_at(r as usize) {
                    continue;
                }
                let len = match key_raw_bytes(g, k, v, r as u16) {
                    Some(bytes) => bytes.len() as u64,
                    None => {
                        let d = crate::guard::opt_slice(v.data_mut_ptr().cast::<usize>(), r as usize + 1)[r as usize];
                        toast_raw_size(d)? as u64
                    }
                };
                row_bytes += 2 * len;
            }
            bytes += row_bytes;
            if out.n_active > 0 && bytes > cap {
                *it = saved;
                break;
            }
            out.mask[(r >> 6) as usize] |= 1u64 << (r & 63);
            out.n_active += 1;
        }
        Ok(out.n_active > 0)
    };
    pub fn genkeys_free_res(g: &mut RsAggGenKeys) => {
        let (scratch, owned, nkeys, gens, codes) = (g.scratch, g.owned, g.nkeys, g.agen, g.codes);
        for i in 0..nkeys {
            if let Some(key) = core::ptr::NonNull::new(gens[i].cast()) {
                RsGenKey::free(Some(key));
                sift_pg_base::guard::free_opt(codes[i]);
            }
        }
        sift_r3_mcxt_delete(scratch);
        sift_pg_base::pg::externs::sift_rs_owned_drop(owned);
    };
}
pub extern "C" fn sift_agg_genkeys_new(
    cx: Option<McxtRef<'_>>,
    spec: Option<PgRef<'_, CSiftAggSpec>>,
    code_text: bool,
) -> Option<PgRef<'static, RsAggGenKeys>> {
    let (cx, spec) = (cx?, spec?);
    unsafe { PgRef::from_raw(rs_out(|| Ok(genkeys_new_res(cx, &*spec.as_ptr(), code_text)?.as_ptr()))) }
}
pub extern "C" fn sift_agg_genkeys_apply(
    g: Option<PgRef<'_, RsAggGenKeys>>,
    bs: Option<PgRef<'_, CSiftBatchSel>>,
    keyvec: Option<PgRef<'_, Option<PgRef<'_, CSiftVec>>>>,
    insert: bool,
) -> Option<PgRef<'static, Option<PgRef<'static, CSiftVec>>>> {
    let (Some(g), Some(bs)) = (g, bs) else { return None };
    unsafe {
        let raw = rs_out(|| {
            let keys = crate::guard::opt_slice(keyvec.as_ptr().cast(), (*g.as_ptr()).nkeys);
            Ok(genkeys_apply_res(&mut *g.as_ptr(), &*bs.as_ptr(), keys, insert)?.as_ptr().cast::<*const CSiftVec>())
        });
        PgRef::from_raw(raw.cast())
    }
}
pub extern "C" fn sift_agg_genkeys_intern(g: Option<PgRef<'_, RsAggGenKeys>>, k: c_int, d: usize) -> i64 {
    let Some(g) = g else { return 0 };
    rs_out(|| {
        // SAFETY: caller passes a live `RsAggGenKeys` with an initialized `RsGenKey` at `k`.
        let gk = unsafe { &mut *g.as_ptr() }.key_mut(k as usize)?;
        Ok(i64::from(gk.intern(d)?))
    })
}
pub fn sift_agg_genkeys_resolve(g: &RsAggGenKeys, values: &mut [usize], nulls: &[bool], want: u32) {
    for i in 0..g.nkeys {
        if let Some(key) = g.key_at(i)
            && ((want >> i) & 1) != 0
            && !nulls[i]
        {
            values[i] = key.table().datum(values[i] as u32);
        }
    }
}
pub extern "C" fn sift_agg_genkeys_slice(
    g: Option<PgRef<'_, RsAggGenKeys>>,
    bs: Option<PgRef<'_, CSiftBatchSel>>,
    keyvec: Option<PgRef<'_, Option<PgRef<'_, CSiftVec>>>>,
    cap: u64,
    it: Option<PgRef<'_, CSiftBatchIter>>,
    out: Option<PgRef<'_, CSiftBatchSel>>,
) -> bool {
    let (Some(g), Some(bs), Some(it), Some(out)) = (g, bs, it, out) else { return false };
    rs_out(|| unsafe {
        let keys = crate::guard::opt_slice(keyvec.as_ptr().cast(), (*g.as_ptr()).nkeys);
        genkeys_slice_res(&*g.as_ptr(), &*bs.as_ptr(), keys, cap, &mut *it.as_ptr(), &mut *out.as_ptr())
    })
}
pub fn sift_agg_genkeys_bytes(g: &RsAggGenKeys) -> u64 {
    let mut bytes = u64::from(g.dict_cap) * 2 * (size_of::<u32>() as u64);
    for i in 0..g.nkeys {
        if let Some(key) = g.key_at(i) {
            bytes += key.table().bytes() + (SIFT_VEC_LEN * size_of::<i64>()) as u64;
        }
        for rk in g.raw[i].iter().flatten() {
            bytes += rk.memory_bytes();
        }
    }
    bytes
}
pub unsafe extern "C" fn sift_agg_genkeys_is(g: *const RsAggGenKeys, k: c_int) -> bool {
    unsafe { !(&*g).agen[k as usize].is_null() }
}
pub extern "C" fn sift_agg_genkeys_typid(g: Option<PgRef<'_, RsAggGenKeys>>, k: c_int) -> u32 {
    g.map_or(0, |g| unsafe { (&*g.as_ptr()).typid[k as usize] })
}
/// # Safety
/// The output buffer and its allocation context must be live for the append.
pub fn sift_agg_genkeys_put(g: &RsAggGenKeys, k: c_int, code: i64, out: &mut CSiftHugeBytes) {
    rs_void(|| {
        let ki = k as usize;
        let d = g.key(ki)?.table().datum(code as u32);
        ca::append_datum(g.typbyval[ki], out, i32::from(g.typlen[ki]), d as u64)?;
        Ok(())
    });
}
impl RsAggGenKeys {
    #[inline]
    fn scratch_ctx<'a>(&self) -> McxtRef<'a> {
        unsafe { &*self.scratch }
    }
}
fn with_scratch<T: Copy + Default>(scratch: McxtRef<'_>, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    rs_out(|| unsafe {
        let res = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.as_ptr());
            f()
        };
        sift_r3_mcxt_reset(scratch.as_ptr());
        res
    })
}
pub fn sift_agg_genkeys_get<F: FnOnce()>(
    g: &mut RsAggGenKeys,
    k: c_int,
    read: impl FnOnce() -> Result<(usize, F), SiftError>,
) -> i64 {
    let scratch = g.scratch_ctx();
    with_scratch(scratch, || {
        read().and_then(|(val, advance)| {
            let code = g.key_mut(k as usize)?.intern(val)?;
            advance();
            Ok(i64::from(code))
        })
    })
}
pub fn sift_agg_genkeys_equal(
    g: &RsAggGenKeys,
    k: c_int,
    read: impl FnOnce() -> Result<(usize, usize), SiftError>,
) -> bool {
    with_scratch(g.scratch_ctx(), || read().and_then(|(a, b)| g.key(k as usize)?.equal(a, b)))
}
pub fn sift_agg_genkeys_reset(g: &mut RsAggGenKeys) {
    g.raw_presize = 0;
    g.raw_probes = [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS];
    g.raw_misses = [[0; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS];
    g.raw_bypass = [[false; N_VEC_TYPES]; SIFT_AGG_MAX_KEYS];
    for i in 0..g.nkeys {
        if let Some(key) = g.key_at_mut(i) {
            key.reset();
            for rk in g.raw[i].iter_mut().flatten() {
                rk.reset();
            }
            g.nan_code[i] = 0;
        }
    }
}
pub(crate) const EMPTY_KEY_VECTOR: CSiftVec = CSiftVec::empty_typed(SVEC_I64);
pub(super) fn sift_agg_genkeys_spec(g: &RsAggGenKeys) -> &CSiftAggSpec {
    &g.spec
}
pub fn sift_agg_genkeys_datum(g: &RsAggGenKeys, k: c_int, code: i64) -> usize {
    g.key(k as usize).map_or_else(|e| rs_out(|| Err(e)), |key| key.table().datum(code as u32))
}
pub fn sift_agg_genkeys_hash(g: &RsAggGenKeys, k: c_int, code: i64) -> u32 {
    g.key(k as usize).map_or_else(|e| rs_out(|| Err(e)), |key| key.table().code_hash(code as u32))
}
