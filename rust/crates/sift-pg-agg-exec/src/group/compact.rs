use crate::abi::agg::{CAggSet, CSiftAggGroup, CSiftKeyDict};
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::svec_typed::SvecSlice;
use crate::abi::vec::{
    CSiftBatchSel, CSiftGranuleDict, CSiftPackSpec, CSiftStrView, PG_MAX_ALLOC_SIZE, SVEC_DICT32, SVEC_I32, SVEC_I64,
};
use crate::c::sift_host_limit_get;
use crate::common::{agg_class_of_oid, agg_col_class, int_width_of_oid, pg_alloc_bytes, vec_int_at, vec_is_valid};
use crate::consts::{
    INT2OID, INT4OID, INT8OID, SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use crate::group::compact_table::{CompactLayout, CompactTable};
use crate::group::fast::{CSiftInlineKey16, sift_pack_batch};
use crate::group::str_keys::add_text_rows;
use crate::group::table_mem::{TableBuf, TableMem};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::DictView;
use core::mem::size_of;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_ht::hash::{hash_bytes, hash1};
use sift_vec::VEC_LEN;
const CMP_FIRST_CAP: u64 = 1024;
const CMP_ROWS_MAX: u64 = 1u64 << 31;
const CMP_MAX_KW: usize = 8;
use crate::consts::{CMP_MAX_WORDS, CMP_NO_ID};
#[inline]
unsafe fn spill_arena_limit() -> u64 {
    let lim = unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) };
    (lim.max(0) as u64) / 2
}
#[inline]
pub const fn state_words(call: &CSiftAggCall) -> i32 {
    if call.fclause != 0 || call.nxcols != 0 {
        return -1;
    }
    let kind = call.kind;
    let t = call.arg.typid;
    let cls = agg_col_class(t, call.arg.scale);
    match kind {
        SAGG_COUNT_STAR => 0,
        SAGG_COUNT_DISTINCT => {
            if (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL) && t != NUMERICOID {
                0
            } else {
                -1
            }
        }
        SAGG_COUNT => {
            if matches!(t, crate::consts::BOOLOID | INT2OID | INT4OID | INT8OID) {
                1
            } else {
                -1
            }
        }
        SAGG_SUM | SAGG_AVG => {
            if t == INT2OID || t == INT4OID {
                2
            } else if t == INT8OID {
                3
            } else if cls == SAGG_C_F64 {
                4
            } else {
                -1
            }
        }
        SAGG_MIN | SAGG_MAX if int_width_of_oid(t) != 0 || cls == SAGG_C_F64 => 2,
        _ => -1,
    }
}
/// The compact table of a grouping set, with what turns the rows of a batch into its keys.
#[derive(Debug)]
pub struct CompactGroups {
    pub table: CompactTable,
    /// Where the state of each aggregate begins in a slot, negative for one that the count gives.
    pub state_at: TableBuf<i8>,
    /// Keys of two inline words that are packed from several columns.
    pack: Option<CSiftPackSpec>,
    /// The key column with the text, when there is one.
    pub text_key: Option<usize>,
    row_keys: TableBuf<u64>,
    /// What the codes of the dictionary in `dict_gen` became: numbers of texts, or tags and text offsets.
    code_ids: TableBuf<u32>,
    pub(super) code_texts: TableBuf<u64>,
    dict_gen: u64,
    pub(super) codes_seen: u32,
    rows: u64,
    sums_of_32_bits: bool,
    /// A text of the batch found no memory.
    text_failed: bool,
    pub emitted: TableBuf<Acc>,
}
impl CompactGroups {
    pub fn bytes(&self) -> u64 {
        (self.table.bytes() + self.code_bytes()) as u64
    }
    fn code_bytes(&self) -> usize {
        self.code_ids.cap() * size_of::<u32>() + self.code_texts.cap() * size_of::<u64>()
    }
    /// The bytes of the table while it takes `n` more texts of `bytes` bytes in all.
    fn peak(&self, bytes: usize, n: usize) -> u64 {
        self.table.peak_with_texts(n, bytes).map_or(u64::MAX, |peak| (peak + self.code_bytes()) as u64)
    }
    pub const fn pack(&self) -> Option<&CSiftPackSpec> {
        self.pack.as_ref()
    }
    pub fn free(&mut self) {
        self.table.free();
        self.state_at.free();
        self.row_keys.free();
        self.code_ids.free();
        self.code_texts.free();
        self.emitted.free();
    }
}
struct CompactPlan {
    layout: CompactLayout,
    pack: Option<CSiftPackSpec>,
    text_key: Option<usize>,
    sums_of_32_bits: bool,
}
type Keys = (usize, Option<CSiftPackSpec>, Option<usize>);
/// The words of a key, how it is packed, and which column is a text.
fn key_plan(spec: &CSiftAggSpec, set: &CAggSet) -> Option<Keys> {
    if set.packed {
        return Some((2, Some(set.pack), None));
    }
    let nk = set.nk as usize;
    let type_of = |i: usize| spec.keys[set.kidx[i] as usize].typid;
    if !set.wide {
        return (int_width_of_oid(type_of(0)) != 0).then_some((1, None, None));
    }
    if nk == 1 {
        return Some((1, None, Some(0)));
    }
    if nk > CMP_MAX_KW {
        return None;
    }
    let mut text_key = None;
    for i in 0..nk {
        let t = type_of(i);
        if agg_class_of_oid(t) == SAGG_C_TEXT && text_key.is_none() {
            text_key = Some(i);
        } else if int_width_of_oid(t) == 0 && t != NUMERICOID {
            return None;
        }
    }
    text_key.map(|at| (nk, None, Some(at)))
}
fn compact_plan(g: &CSiftAggGroup, set: &CAggSet, spec: &CSiftAggSpec) -> Option<CompactPlan> {
    if spec.sets.count() != 0
        || g.nfilters != 0
        || g.ndist() > 0
        || set.nk == 0
        || set.ht.lock_at() != 0
        || !g.gkeys.is_null()
    {
        return None;
    }
    let (mut sums, mut sums_of_32_bits) = (0, false);
    for a in &*spec.calls {
        let words = usize::try_from(state_words(a)).ok()?;
        sums += words;
        sums_of_32_bits |= words == 2 && (a.kind == SAGG_SUM || a.kind == SAGG_AVG);
    }
    let (kw, pack, text_key) = key_plan(spec, set)?;
    let layout = CompactLayout::new(kw, sums, text_key == Some(0), false, CMP_MAX_WORDS)?;
    let avail = g.budget.saturating_sub(g.dist_budget);
    let slot_bytes = (layout.sw * size_of::<u64>()) as u64;
    (CMP_FIRST_CAP * slot_bytes <= avail && u64::from(spec.groups_est) * slot_bytes * 12 / 5 <= avail)
        .then_some(CompactPlan { layout, pack, text_key, sums_of_32_bits })
}
pub unsafe fn group_compact_eligible(g_raw: *const CSiftAggGroup, set_raw: *const CAggSet) -> bool {
    unsafe { compact_plan(&*g_raw, &*set_raw, &*(*g_raw).spec) }.is_some()
}
fn cap_for(g: &CSiftAggGroup, spec: &CSiftAggSpec, sw: usize) -> u64 {
    let slot_bytes = (sw as u64) * 8;
    let est = u64::from(spec.groups_est);
    let room = g.budget / 4 / slot_bytes;
    if est > 0 && est <= 128 {
        return 256;
    }
    if est > 0 && est <= 256 {
        return 512;
    }
    let mut cap = CMP_FIRST_CAP;
    while est >= 4 * (VEC_LEN as u64) && cap * 5 < est.min(room) * 8 {
        cap *= 2;
    }
    cap
}
unsafe fn compact_new(g: &CSiftAggGroup, set: &CAggSet) -> Result<*mut CompactGroups, SiftError> {
    let spec = unsafe { &*g.spec };
    if g.spilled || set.ht.count() != 0 || !set.tlht.is_null() || !set.spill.is_null() {
        return Ok(ptr::null_mut());
    }
    let Some(plan) = compact_plan(g, set, spec) else {
        return Ok(ptr::null_mut());
    };
    // SAFETY: the context of the group lives longer than its tables.
    let mem = unsafe { TableMem::context(g.cx) };
    let full = || SiftError::oom("out of memory initializing compact group table", "");
    let mut state_at = TableBuf::zeroed(mem, spec.calls.len()).ok_or_else(full)?;
    let mut at = plan.layout.sum0 as i32;
    for (state_at, call) in state_at.iter_mut().zip(&*spec.calls) {
        let words = state_words(call);
        *state_at = if words > 0 { at as i8 } else { -1 };
        at += words;
    }
    let kw = plan.layout.kw;
    let row_keys = if plan.text_key.is_some() && kw >= 2 { VEC_LEN * kw } else { 0 };
    let groups = CompactGroups {
        table: CompactTable::new(mem, plan.layout, cap_for(g, spec, plan.layout.sw) as usize).ok_or_else(full)?,
        state_at,
        pack: plan.pack,
        text_key: plan.text_key,
        row_keys: TableBuf::zeroed(mem, row_keys).ok_or_else(full)?,
        code_ids: TableBuf::new(mem),
        code_texts: TableBuf::new(mem),
        dict_gen: 0,
        codes_seen: 0,
        rows: 0,
        sums_of_32_bits: plan.sums_of_32_bits,
        text_failed: false,
        emitted: TableBuf::new(mem),
    };
    let place = unsafe { pg_alloc_bytes(g.cx, size_of::<CompactGroups>(), 8, true)? }.cast::<CompactGroups>();
    unsafe { place.write(groups) };
    Ok(place)
}
impl CompactGroups {
    /// Forgets the codes of another dictionary.
    fn use_dict(&mut self, dict: &CSiftKeyDict) -> Result<(), SiftError> {
        let n = dict.d.n as usize;
        let strm = self.table.layout.strm;
        let known = if strm { self.code_texts.len() } else { self.code_ids.len() };
        if dict.gen_id != 0 && dict.gen_id == self.dict_gen && n == known {
            return Ok(());
        }
        let ok = if strm { self.code_texts.reset(n, 0) } else { self.code_ids.reset(n, CMP_NO_ID) };
        (self.dict_gen, self.codes_seen) = (dict.gen_id, 0);
        ok.then_some(()).ok_or_else(|| SiftError::oom("out of memory for the codes of a dictionary", ""))
    }
    fn code_id(&mut self, dict: DictView<'_>, code: usize) -> u32 {
        if self.code_ids[code] == CMP_NO_ID {
            self.code_ids[code] = self.text_id(dict.entry(code));
            self.codes_seen += 1;
        }
        self.code_ids[code]
    }
    fn text_id(&mut self, text: &[u8]) -> u32 {
        let id = self.table.intern(hash_bytes(text), text);
        self.text_failed |= id.is_none();
        id.unwrap_or(CMP_NO_ID)
    }
    fn knows_code(&self, code: usize) -> bool {
        if self.table.layout.strm { self.code_texts[code] >> 32 != 0 } else { self.code_ids[code] != CMP_NO_ID }
    }
}
pub(super) fn text_memory_error() -> SiftError {
    SiftError::oom("out of memory for the text keys of a group table", "")
}
/// The text key column of a batch.
#[derive(Clone, Copy)]
enum TextKeys<'a> {
    Codes(&'a [u32], DictView<'a>),
    Views(&'a [CSiftStrView]),
}
impl<'a> TextKeys<'a> {
    /// `None` for a vector without text storage, which only a batch of NULL keys may have.
    ///
    /// # Safety
    /// The first `rows` lanes of `kv` are initialized, and its dictionary is valid when it has codes.
    unsafe fn new(kv: &'a CSiftVec, rows: usize) -> Option<Self> {
        match unsafe { SvecSlice::from_raw(kv.ty(), kv.data_mut_ptr(), rows) }? {
            SvecSlice::Dict32(codes) => {
                let dict = unsafe { DictView::new(&*kv.dict_ptr().cast::<CSiftGranuleDict>()) };
                Some(Self::Codes(codes, dict))
            }
            SvecSlice::StrView(views) => Some(Self::Views(views)),
            _ => None,
        }
    }
}
unsafe fn compact_str_fits(
    c: &mut CompactGroups,
    g: &CSiftAggGroup,
    kv: &CSiftVec,
    keys: Option<TextKeys<'_>>,
    n: usize,
    budget: u64,
) -> Result<bool, SiftError> {
    if keys.is_none() && g.sel[..n].iter().any(|&r| unsafe { vec_is_valid(kv, usize::from(r)) }) {
        return Err(SiftError::invariant("invalid compact text vector"));
    }
    let d_ptr = if kv.ty() == SVEC_DICT32 { kv.dict_ptr().cast::<CSiftKeyDict>() } else { ptr::null() };
    if !d_ptr.is_null() {
        let kd = unsafe { &*d_ptr };
        c.use_dict(kd)?;
        if c.codes_seen == kd.d.n {
            return Ok(true);
        }
        let total_bytes = unsafe { *kd.d.off.add(kd.d.n as usize) } as usize;
        let rem_n = if c.table.layout.strm { 0 } else { kd.d.n - c.codes_seen };
        if c.peak(total_bytes, rem_n as usize) <= budget {
            return Ok(true);
        }
    }
    let mut added = 0usize;
    let mut nstr = 0;
    for &row in &g.sel[..n] {
        let r = usize::from(row);
        if !unsafe { vec_is_valid(kv, r) } {
            continue;
        }
        match keys {
            Some(TextKeys::Codes(codes, dict)) => {
                let code = codes[r] as usize;
                if c.knows_code(code) {
                    continue;
                }
                added += dict.entry(code).len();
            }
            Some(TextKeys::Views(views)) => added += views[r].len as usize,
            None => continue,
        }
        nstr += 1;
    }
    Ok(c.peak(added, if c.table.layout.strm { 0 } else { nstr }) <= budget)
}
unsafe fn key_rows(
    c: &mut CompactGroups,
    g: &mut CSiftAggGroup,
    set: &CAggSet,
    keyvec: *const *mut CSiftVec,
    n: u16,
    text_id: impl Fn(&mut CompactGroups, usize) -> u32,
) {
    let kw = c.table.layout.kw;
    if kw == 1 {
        let kv = unsafe { &*(*keyvec.add(set.kidx[0] as usize)) };
        for k in 0..usize::from(n) {
            let r = usize::from(g.sel[k]);
            let valid = unsafe { vec_is_valid(kv, r) };
            let x = if !valid {
                0i64
            } else if c.text_key.is_some() {
                i64::from(text_id(c, r))
            } else {
                unsafe { vec_int_at(kv, r) }
            };
            g.ikey[k] = CSiftInlineKey16 { u64s: [x as u64, u64::from(!valid)] };
            g.hash[k] = hash1(x as u64);
        }
        return;
    }
    let nk = set.nk as usize;
    let mut kvs = [ptr::null_mut::<CSiftVec>(); 12];
    for (i, slot) in kvs.iter_mut().enumerate().take(nk) {
        *slot = unsafe { *keyvec.add(set.kidx[i] as usize) };
    }
    let Some(text_key) = c.text_key else {
        let Some(pack) = &c.pack else { return };
        unsafe { sift_pack_batch(pack, kvs.as_ptr(), g.sel.as_ptr(), n, g.hash.as_mut_ptr(), g.ikey.as_mut_ptr()) };
        return;
    };
    for k in 0..usize::from(n) {
        let r = usize::from(g.sel[k]);
        let mut nulls = 0u64;
        for (i, &kv_ptr) in kvs.iter().enumerate().take(kw) {
            let kv = unsafe { &*kv_ptr };
            let valid = unsafe { vec_is_valid(kv, r) };
            nulls |= u64::from(!valid) << i;
            let val = if !valid {
                0u64
            } else if i == text_key {
                u64::from(text_id(c, r))
            } else {
                unsafe { vec_int_at(kv, r) as u64 }
            };
            c.row_keys[k * kw + i] = val;
        }
        let key = &mut c.row_keys[k * kw..][..kw];
        key[text_key] |= nulls << 32;
        g.hash[k] = c.table.layout.key_hash(key);
    }
}
pub unsafe fn sift_rs_group_compact_batch(
    g_raw: *mut CSiftAggGroup,
    set_raw: *mut CAggSet,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    slots: &mut [usize; VEC_LEN],
) -> Result<(u16, u8), SiftError> {
    let (g, set) = unsafe { (&mut *g_raw, &mut *set_raw) };
    if !set.is_compact() {
        if set.cmp_off {
            return Ok((0, 0));
        }
        let groups = unsafe { compact_new(g, set)? };
        set.cmp_off = groups.is_null();
        // SAFETY: the table is new.
        unsafe { set.own_compact(groups) };
    }
    // SAFETY: the table is no part of the set, which stays readable beside it.
    let (Some(c), set) = (unsafe { ((*set_raw).compact_mut(), &*set_raw) }) else {
        return Ok((0, 0));
    };
    let n = unsafe {
        let bs = &*bs;
        sift_simd::bits::mask_to_sel16(&mut g.sel, &bs.mask, bs.n_raw)
    };
    if (c.sums_of_32_bits || c.table.layout.cnt_hi) && c.rows + u64::from(n) >= CMP_ROWS_MAX {
        return Ok((0, 2));
    }
    let budget = if g.budget == u64::MAX { u64::MAX } else { g.budget - g.dist_budget };
    let first = unsafe { &*(*keyvec.add(set.kidx[0] as usize)) };
    let groups = if c.table.layout.strm && first.ty() == SVEC_DICT32 {
        u64::from(u32::from(n).min(unsafe { (*first.dict_ptr().cast::<CSiftGranuleDict>()).n }))
    } else {
        u64::from(n)
    };
    let reserve_ok = c.table.reserve(groups, budget);
    let text_at = c.text_key.map(|key| set.kidx[key] as usize);
    let keys = text_at.and_then(|at| unsafe { TextKeys::new(&**keyvec.add(at), usize::from((*bs).n_raw)) });
    let str_ok = if !reserve_ok {
        false
    } else if let Some(text_at) = text_at {
        let skv = unsafe { &**keyvec.add(text_at) };
        let lim = unsafe { spill_arena_limit() };
        let str_budget = budget.min(lim);
        unsafe { compact_str_fits(c, g, skv, keys, usize::from(n), str_budget)? }
    } else {
        true
    };
    if !str_ok {
        return Ok((0, 3));
    }
    if c.table.layout.strm {
        let rows = usize::from(n);
        unsafe { add_text_rows(c, first, &g.sel[..rows], &mut g.hash[..rows]) }?;
        c.rows += u64::from(n);
        return Ok((0, 1));
    }
    let kw = c.table.layout.kw;
    if kw == 1 && c.text_key.is_none() && first.all_valid && matches!(first.ty(), SVEC_I32 | SVEC_I64) {
        let (data_i32, data_u64) = (first.data_mut_ptr().cast::<i32>(), first.data_mut_ptr().cast::<u64>());
        let is_i32 = first.ty() == SVEC_I32;
        for (slot, &row) in slots.iter_mut().zip(&g.sel[..usize::from(n)]) {
            let r = usize::from(row);
            // SAFETY: the column has a value for each selected row.
            let key = unsafe { if is_i32 { i64::from(*data_i32.add(r)) as u64 } else { *data_u64.add(r) } };
            *slot = c.table.count_word(key);
        }
    } else {
        match keys {
            Some(TextKeys::Codes(codes, dict)) => unsafe {
                key_rows(c, g, set, keyvec, n, |c, r| c.code_id(dict, codes[r] as usize));
            },
            Some(TextKeys::Views(views)) => unsafe {
                key_rows(c, g, set, keyvec, n, |c, r| c.text_id(views[r].as_bytes()));
            },
            None => unsafe { key_rows(c, g, set, keyvec, n, |_, _| CMP_NO_ID) },
        }
        if c.text_failed {
            return Err(text_memory_error());
        }
        for (k, slot) in slots.iter_mut().enumerate().take(n.into()) {
            let key = if c.row_keys.is_empty() { &g.ikey[k].u64s[..] } else { &c.row_keys[k * kw..][..kw] };
            let is_null = kw == 1 && g.ikey[k].u64s[1] != 0;
            *slot = if is_null { c.table.null_group() } else { c.table.find(g.hash[k], key) };
            c.table.add_rows(*slot, 1);
        }
    }
    c.rows += u64::from(n);
    let (groups, has_sums) = (c.table.len(), c.state_at.iter().any(|&at| at >= 0));
    let use_gid = n >= 16 && (groups <= usize::from(n) / 2 || groups < c.table.cap() / 2);
    let action = if !has_sums {
        1
    } else if use_gid {
        4
    } else {
        5
    };
    Ok((n, action))
}
