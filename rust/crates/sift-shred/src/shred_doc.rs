//! Shredder document containers, column storage, repetition groups, and wildcard
//! key dictionary (`SiftShredDoc`, `SiftShredCol`, `SiftShredGroup`, `SiftShredPay`).

use core::ops::Range;
use std::collections::HashMap;

use crate::schema::{
    ColTag, DEFAULT_MAX_BYTES, DEFAULT_MAX_ELEMS, DEFAULT_MAX_KEYS, MAX_KEY_BYTES, NO_KEY,
    ShredSpec, ShredState, ShredType,
};
use crate::shred_batch::{expand_parents, minmax_f64, minmax_i64, state_counts};

/// Per-document limits (`SiftShredLimits` in `src/col/shred/shred.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ShredLimits {
    pub max_elems: u32,
    pub max_bytes: u32,
    pub max_keys: u32,
}

impl Default for ShredLimits {
    fn default() -> Self {
        Self {
            max_elems: DEFAULT_MAX_ELEMS,
            max_bytes: DEFAULT_MAX_BYTES,
            max_keys: DEFAULT_MAX_KEYS,
        }
    }
}

/// Decision returned by `Shredder::key` (`SiftShredKey`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShredKeyAction {
    Skip,
    Take,
    Stop,
}

/// Target that the next delivered value binds to (`SiftShredTarget`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShredTarget {
    None,
    Leaf(usize),
    List(usize),
    Elem(usize),
    Object(usize),
}

/// Typed columnar value storage for one shredded leaf column.
#[derive(Clone, Debug, PartialEq)]
pub enum ColData {
    Int(Vec<i64>),
    Float(Vec<f64>),
    Text(Vec<(u32, u32)>),
}

impl ColData {
    pub(crate) fn for_type(ty: ShredType) -> Self {
        if ty.is_textual() {
            Self::Text(Vec::new())
        } else if ty.is_float() {
            Self::Float(Vec::new())
        } else {
            Self::Int(Vec::new())
        }
    }

    pub(crate) fn clear(&mut self) {
        match self {
            Self::Int(v) => v.clear(),
            Self::Float(v) => v.clear(),
            Self::Text(v) => v.clear(),
        }
    }

    pub(crate) fn push_zero(&mut self) {
        match self {
            Self::Int(v) => v.push(0),
            Self::Float(v) => v.push(0.0),
            Self::Text(v) => v.push((0, 0)),
        }
    }

    #[inline]
    pub fn as_i64(&self) -> Option<&[i64]> {
        match self {
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub fn as_f64(&self) -> Option<&[f64]> {
        match self {
            Self::Float(v) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub fn as_text_spans(&self) -> Option<&[(u32, u32)]> {
        match self {
            Self::Text(v) => Some(v),
            _ => None,
        }
    }
}

/// Column output of one shredded document (`SiftShredCol`).
#[derive(Clone, Debug, PartialEq)]
pub struct ShredCol {
    pub state: Vec<ShredState>,
    pub tag: Vec<ColTag>,
    pub data: ColData,
    pub ovf: u32,
}

impl ShredCol {
    pub(crate) fn new(ty: ShredType) -> Self {
        Self {
            state: Vec::new(),
            tag: Vec::new(),
            data: ColData::for_type(ty),
            ovf: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.state.clear();
        self.tag.clear();
        self.data.clear();
        self.ovf = 0;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.state.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.state.is_empty()
    }

    #[inline]
    pub fn state_counts(&self) -> [u32; 4] {
        state_counts(&self.state)
    }

    #[inline]
    pub fn minmax_i64(&self) -> Option<(i64, i64)> {
        minmax_i64(&self.state, self.data.as_i64()?)
    }

    #[inline]
    pub fn minmax_f64(&self) -> Option<(f64, f64)> {
        minmax_f64(&self.state, self.data.as_f64()?)
    }
}

/// Repetition group output (`SiftShredGroup`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShredGroup {
    pub n: u32,
    pub pn: u32,
    pub end: Vec<u32>,
    pub lstate: Vec<ShredState>,
    pub ltag: Vec<ColTag>,
    pub keyid: Vec<u32>,
}

impl ShredGroup {
    pub(crate) fn reset(&mut self) {
        self.n = 0;
        self.pn = 0;
        self.end.clear();
        self.lstate.clear();
        self.ltag.clear();
        self.keyid.clear();
    }

    #[inline]
    pub fn range(&self, p: usize) -> Range<usize> {
        let lo = if p == 0 { 0 } else { self.end[p - 1] as usize };
        lo..self.end[p] as usize
    }

    #[inline]
    pub fn expand_parents(&self) -> Vec<u32> {
        expand_parents(&self.end)
    }
}

/// Raw JSONB fallback payload stored for an `Overflow` slot (`SiftShredPay`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShredPayload {
    pub key: i32,
    pub slot: u32,
    pub bytes: Vec<u8>,
    pub tag: ColTag,
}

/// Shredded output of a single document (`SiftShredDoc`).
#[derive(Clone, Debug, PartialEq)]
pub struct ShredDoc {
    pub cols: Vec<ShredCol>,
    pub groups: Vec<ShredGroup>,
    pub text: Vec<u8>,
    pub nelems: u32,
    pub payloads: Vec<ShredPayload>,
    pay_index: HashMap<(i32, u32), usize>,
}

impl ShredDoc {
    pub(crate) fn new(spec: &ShredSpec) -> Self {
        Self {
            cols: spec.cols.iter().map(|c| ShredCol::new(c.ty)).collect(),
            groups: (0..spec.groups.len())
                .map(|_| ShredGroup::default())
                .collect(),
            text: Vec::new(),
            nelems: 0,
            payloads: Vec::new(),
            pay_index: HashMap::new(),
        }
    }

    pub(crate) fn reset(&mut self) {
        for g in &mut self.groups {
            g.reset();
        }
        for c in &mut self.cols {
            c.reset();
        }
        self.text.clear();
        self.nelems = 0;
        self.payloads.clear();
        self.pay_index.clear();
    }

    pub fn text_bytes(&self, col: usize, slot: usize) -> Option<&[u8]> {
        let c = self.cols.get(col)?;
        if *c.state.get(slot)? != ShredState::Value {
            return None;
        }
        let &(off, len) = c.data.as_text_spans()?.get(slot)?;
        self.text.get(off as usize..(off as usize) + (len as usize))
    }

    pub fn text_str(&self, col: usize, slot: usize) -> Option<&str> {
        core::str::from_utf8(self.text_bytes(col, slot)?).ok()
    }

    pub fn payload(&self, key: i32, slot: u32) -> Option<&ShredPayload> {
        let &idx = self.pay_index.get(&(key, slot))?;
        self.payloads.get(idx)
    }

    pub(crate) fn push_payload(&mut self, key: i32, slot: u32, bytes: Vec<u8>, tag: ColTag) {
        let idx = self.payloads.len();
        self.payloads.push(ShredPayload {
            key,
            slot,
            bytes,
            tag,
        });
        self.pay_index.insert((key, slot), idx);
    }
}

/// Wildcard key dictionary used by `GroupKind::Map`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyDict {
    keys: Vec<Vec<u8>>,
    index: HashMap<Vec<u8>, u32>,
}

impl KeyDict {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.keys.clear();
        self.index.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    #[inline]
    pub fn find(&self, key: &[u8]) -> Option<u32> {
        self.index.get(key).copied()
    }

    #[inline]
    pub fn get(&self, id: u32) -> Option<&[u8]> {
        self.keys.get(id as usize).map(Vec::as_slice)
    }

    pub fn intern(&mut self, key: &[u8], max_keys: u32) -> u32 {
        if let Some(&id) = self.index.get(key) {
            return id;
        }
        if self.keys.len() >= max_keys as usize || key.len() > MAX_KEY_BYTES as usize {
            return NO_KEY;
        }
        let id = self.keys.len() as u32;
        let owned = key.to_vec();
        self.keys.push(owned.clone());
        self.index.insert(owned, id);
        id
    }
}
