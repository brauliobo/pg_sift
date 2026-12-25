//! Event-driven and PostgreSQL JSONB document shredder matching
//! `src/col/shred/shred.c` and `src/col/shred/pg.c`.

use sift_host::SiftError;

pub use crate::shred_batch::{
    BatchException, BatchShredder, ShredBatch, expand_parents, minmax_f64, minmax_i64, state_bits,
    state_counts,
};
pub use crate::shred_doc::{
    ColData, KeyDict, ShredCol, ShredDoc, ShredGroup, ShredKeyAction, ShredLimits, ShredPayload,
    ShredTarget,
};

use crate::dec::{ShredDec, f8_exact_int, int_fits};
use crate::jsonb::{
    DEFAULT_MAX_DEPTH, JsonbContainer, JsonbOwned, JsonbValueRef, PgNumeric, cmp_jsonb_key,
};
use crate::schema::{
    ColTag, GroupKind, NO_KEY, NodeKind, ShredNode, ShredSpec, ShredState, ShredType, ovf_flags,
};

const LOOKUP_RATIO: usize = 3;

#[derive(Clone, Debug)]
struct FlatNode {
    kind: NodeKind,
    col: usize,
    ty: ShredType,
    maxlen: u32,
    group: usize,
    pgroup: usize,
    elem: Option<usize>,
    members: Vec<(Vec<u8>, usize)>,
}

impl FlatNode {
    fn find_member(&self, key: &[u8]) -> Option<usize> {
        self.members
            .binary_search_by(|(k, _)| cmp_jsonb_key(k, key))
            .ok()
            .map(|i| self.members[i].1)
    }
}

fn flatten_tree(node: &ShredNode, out: &mut Vec<FlatNode>) -> usize {
    let idx = out.len();
    out.push(FlatNode {
        kind: node.kind,
        col: node.col,
        ty: node.ty,
        maxlen: node.maxlen,
        group: node.group,
        pgroup: node.pgroup,
        elem: None,
        members: Vec::new(),
    });
    if let Some(elem) = node.elem.as_deref() {
        let elem_id = flatten_tree(elem, out);
        out[idx].elem = Some(elem_id);
    }
    let mut members = Vec::with_capacity(node.members.len());
    for m in &node.members {
        let child_id = flatten_tree(&m.node, out);
        members.push((m.key.as_bytes().to_vec(), child_id));
    }
    out[idx].members = members;
    idx
}

#[derive(Clone, Debug)]
struct ShredFrame {
    node: usize,
    pending: Option<usize>,
    keyid: u32,
    matched: usize,
    truncated: bool,
    ev_payload: Option<Vec<u8>>,
    evtag: ColTag,
}

/// Event-driven and PostgreSQL JSONB document shredder (`SiftShred`).
#[derive(Clone, Debug)]
pub struct Shredder {
    spec: ShredSpec,
    nodes: Vec<FlatNode>,
    doc: ShredDoc,
    dict: KeyDict,
    limits: ShredLimits,
    frames: Vec<ShredFrame>,
    root_done: bool,
    docdepth: usize,
    any_length: bool,
    keep_payloads: bool,
    evtag: ColTag,
    ev_payload: Option<Vec<u8>>,
}

impl Shredder {
    pub fn new(spec: ShredSpec, limits: ShredLimits) -> Self {
        let mut nodes = Vec::new();
        let _ = flatten_tree(&spec.root, &mut nodes);
        let doc = ShredDoc::new(&spec);
        Self {
            spec,
            nodes,
            doc,
            dict: KeyDict::new(),
            limits,
            frames: Vec::with_capacity(34),
            root_done: false,
            docdepth: 0,
            any_length: false,
            keep_payloads: false,
            evtag: ColTag::Unknown,
            ev_payload: None,
        }
    }

    pub fn set_keep_payloads(&mut self, keep: bool) {
        self.keep_payloads = keep;
    }

    pub fn set_any_length(&mut self, any_length: bool) {
        self.any_length = any_length;
    }

    #[inline]
    pub fn spec(&self) -> &ShredSpec {
        &self.spec
    }

    #[inline]
    pub fn doc(&self) -> &ShredDoc {
        &self.doc
    }

    #[inline]
    pub fn dict(&self) -> &KeyDict {
        &self.dict
    }

    pub(crate) fn into_dict(self) -> KeyDict {
        self.dict
    }

    pub fn reset_keys(&mut self) {
        self.dict.clear();
    }

    pub fn begin(&mut self) {
        self.doc.reset();
        self.frames.clear();
        self.root_done = false;
        self.docdepth = 0;
        self.evtag = ColTag::Unknown;
        self.ev_payload = None;
        self.open_element(0, 0);
    }

    pub fn in_row(&mut self) {
        self.docdepth = 1;
    }

    #[inline]
    pub fn at_root(&self) -> bool {
        self.frames.len() == self.docdepth && (self.docdepth > 0 || !self.root_done)
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.frames.last().is_some_and(|f| f.truncated)
    }

    fn open_element(&mut self, g: usize, keyid: u32) {
        let gd = &self.spec.groups[g];
        let i = self.doc.groups[g].n;
        for &c_idx in &gd.cols {
            let col = &mut self.doc.cols[c_idx];
            col.state.push(ShredState::Absent);
            col.tag.push(ColTag::Unknown);
            col.data.push_zero();
        }
        if gd.kind == GroupKind::Map {
            self.doc.groups[g].keyid.push(keyid);
        }
        self.doc.groups[g].n = i + 1;
        for &ch_g in &gd.children {
            let ch = &mut self.doc.groups[ch_g];
            let cur_n = ch.n;
            ch.end.push(cur_n);
            ch.lstate.push(ShredState::Absent);
            ch.ltag.push(ColTag::Unknown);
            ch.pn = i + 1;
        }
    }

    fn peek_target(&self) -> Option<usize> {
        if self.frames.is_empty() {
            return if self.root_done { None } else { Some(0) };
        }
        let f = self.frames.last()?;
        let node = &self.nodes[f.node];
        if node.kind == NodeKind::Obj {
            f.pending
        } else if f.truncated {
            None
        } else {
            node.elem
        }
    }

    pub fn target(&self) -> ShredTarget {
        let Some(tid) = self.peek_target() else {
            return ShredTarget::None;
        };
        let n = &self.nodes[tid];
        match n.kind {
            NodeKind::Leaf => ShredTarget::Leaf(n.col),
            NodeKind::Obj => {
                let in_non_obj = self
                    .frames
                    .last()
                    .is_some_and(|f| self.nodes[f.node].kind != NodeKind::Obj);
                if in_non_obj {
                    ShredTarget::Elem(n.group)
                } else {
                    ShredTarget::Object(n.group)
                }
            }
            NodeKind::List | NodeKind::Map => ShredTarget::List(n.group),
        }
    }

    pub fn wants_number(&self) -> bool {
        self.peek_target().is_some_and(|id| {
            self.nodes[id].kind == NodeKind::Leaf && self.nodes[id].ty.is_numeric()
        })
    }

    pub fn object_keys(&self) -> Option<&[(Vec<u8>, usize)]> {
        let f = self.frames.last()?;
        let node = &self.nodes[f.node];
        if node.kind == NodeKind::Obj {
            Some(&node.members)
        } else {
            None
        }
    }

    fn list_set(&mut self, node_id: usize, st: ShredState, tag: ColTag) {
        let g = self.nodes[node_id].group;
        let pg = self.nodes[node_id].pgroup;
        let p = (self.doc.groups[pg].n - 1) as usize;
        self.doc.groups[g].lstate[p] = st;
        self.doc.groups[g].ltag[p] = tag;
    }

    fn pay_keep(&mut self, payload: Option<Vec<u8>>, key: i32, slot: u32, tag: ColTag) {
        if !self.keep_payloads || tag == ColTag::Unknown || tag == ColTag::None {
            return;
        }
        if let Some(bytes) = payload {
            self.doc.push_payload(key, slot, bytes, tag);
        }
    }

    fn list_overflow(&mut self, node_id: usize, payload: Option<Vec<u8>>, tag: ColTag) {
        let g = self.nodes[node_id].group;
        let pg = self.nodes[node_id].pgroup;
        let p = self.doc.groups[pg].n - 1;
        self.doc.groups[g].lstate[p as usize] = ShredState::Overflow;
        self.doc.groups[g].ltag[p as usize] = tag;
        self.pay_keep(payload, -(1 + g as i32), p, tag);
    }

    fn leaf_set(&mut self, node_id: usize, st: ShredState, reason: u32, tag: ColTag) {
        let col_idx = self.nodes[node_id].col;
        let g = self.nodes[node_id].group;
        let slot = (self.doc.groups[g].n - 1) as usize;
        let col = &mut self.doc.cols[col_idx];
        col.state[slot] = st;
        col.tag[slot] = tag;
        col.ovf |= reason;
    }

    fn leaf_overflow(&mut self, node_id: usize, reason: u32, tag: ColTag) {
        let col_idx = self.nodes[node_id].col;
        let g = self.nodes[node_id].group;
        let slot = self.doc.groups[g].n - 1;
        self.leaf_set(node_id, ShredState::Overflow, reason, tag);
        let payload = self.ev_payload.clone();
        self.pay_keep(payload, col_idx as i32, slot, tag);
    }

    fn text_kind(&self, node_id: usize) -> ColTag {
        if self.nodes[node_id].ty == ShredType::AsText && self.evtag != ColTag::String {
            self.evtag
        } else {
            ColTag::Unknown
        }
    }

    fn flag_leaves(&mut self, node_id: usize, reason: u32) {
        match self.nodes[node_id].kind {
            NodeKind::Leaf => {
                self.doc.cols[self.nodes[node_id].col].ovf |= reason;
            }
            NodeKind::Obj => {
                let children: Vec<usize> = self.nodes[node_id]
                    .members
                    .iter()
                    .map(|&(_, id)| id)
                    .collect();
                for child in children {
                    self.flag_leaves(child, reason);
                }
            }
            NodeKind::List | NodeKind::Map => {
                if let Some(elem) = self.nodes[node_id].elem {
                    self.flag_leaves(elem, reason);
                }
            }
        }
    }

    fn mark_overflow(&mut self, node_id: usize, reason: u32, tag: ColTag) {
        match self.nodes[node_id].kind {
            NodeKind::Leaf => self.leaf_overflow(node_id, reason, tag),
            NodeKind::Obj => {
                let children: Vec<usize> = self.nodes[node_id]
                    .members
                    .iter()
                    .map(|&(_, id)| id)
                    .collect();
                for child in children {
                    self.mark_overflow(child, reason, ColTag::None);
                }
            }
            NodeKind::List | NodeKind::Map => {
                let payload = self.ev_payload.clone();
                self.list_overflow(node_id, payload, tag);
                if let Some(elem) = self.nodes[node_id].elem {
                    self.flag_leaves(elem, reason);
                }
            }
        }
    }

    fn take_target(&mut self) -> Option<usize> {
        if self.frames.is_empty() {
            let root = self.peek_target();
            self.root_done = true;
            return root;
        }
        let top_idx = self.frames.len() - 1;
        let node_id = self.frames[top_idx].node;
        if self.nodes[node_id].kind == NodeKind::Obj {
            return self.frames[top_idx].pending.take();
        }
        if self.frames[top_idx].truncated {
            return None;
        }
        if self.doc.nelems >= self.limits.max_elems {
            let ev = self.frames[top_idx].ev_payload.clone();
            let evtag = self.frames[top_idx].evtag;
            self.list_overflow(node_id, ev, evtag);
            if let Some(elem) = self.nodes[node_id].elem {
                self.flag_leaves(elem, ovf_flags::TRUNC);
            }
            self.frames[top_idx].truncated = true;
            return None;
        }
        let keyid = self.frames[top_idx].keyid;
        let g = self.nodes[node_id].group;
        let elem = self.nodes[node_id].elem?;
        self.doc.nelems += 1;
        self.open_element(g, keyid);
        if keyid == NO_KEY {
            let evtag = self.evtag;
            self.mark_overflow(elem, ovf_flags::KEYS, evtag);
            return None;
        }
        Some(elem)
    }

    pub fn key(&mut self, key: &[u8]) -> ShredKeyAction {
        let Some(top_idx) = self.frames.len().checked_sub(1) else {
            return ShredKeyAction::Skip;
        };
        let node_id = self.frames[top_idx].node;
        if self.nodes[node_id].kind == NodeKind::Map {
            let kid = self.dict.intern(key, self.limits.max_keys);
            self.frames[top_idx].keyid = kid;
            return ShredKeyAction::Take;
        }
        let matched = self.frames[top_idx].matched;
        let nmembers = self.nodes[node_id].members.len();
        let found =
            if matched < nmembers && self.nodes[node_id].members[matched].0.as_slice() == key {
                Some(self.nodes[node_id].members[matched].1)
            } else {
                self.nodes[node_id].find_member(key)
            };
        let Some(child_id) = found else {
            return ShredKeyAction::Skip;
        };
        self.frames[top_idx].pending = Some(child_id);
        self.frames[top_idx].matched += 1;
        if self.frames[top_idx].matched == nmembers {
            ShredKeyAction::Stop
        } else {
            ShredKeyAction::Take
        }
    }

    pub fn enter(&mut self, is_array: bool) -> bool {
        self.evtag = if is_array {
            ColTag::Array
        } else {
            ColTag::Object
        };
        let Some(t) = self.take_target() else {
            return false;
        };
        let kind = self.nodes[t].kind;
        if kind == NodeKind::Leaf || (kind == NodeKind::List) != is_array {
            let evtag = self.evtag;
            self.mark_overflow(t, ovf_flags::SHAPE, evtag);
            return false;
        }
        if kind != NodeKind::Obj {
            self.list_set(t, ShredState::Value, ColTag::Unknown);
        }
        let ev_payload = self.ev_payload.clone();
        self.frames.push(ShredFrame {
            node: t,
            pending: None,
            keyid: 0,
            matched: 0,
            truncated: false,
            ev_payload,
            evtag: self.evtag,
        });
        true
    }

    pub fn leave(&mut self) {
        if let Some(f) = self.frames.pop() {
            let n = &self.nodes[f.node];
            if n.kind != NodeKind::Obj {
                let g = n.group;
                let pg = n.pgroup;
                let parent_slot = (self.doc.groups[pg].n - 1) as usize;
                self.doc.groups[g].end[parent_slot] = self.doc.groups[g].n;
            }
        }
    }

    pub fn poison(&mut self) {
        for i in (0..self.frames.len()).rev() {
            let node_id = self.frames[i].node;
            if self.nodes[node_id].kind == NodeKind::Obj {
                continue;
            }
            self.list_set(node_id, ShredState::Overflow, ColTag::Unknown);
            if let Some(elem) = self.nodes[node_id].elem {
                self.flag_leaves(elem, ovf_flags::SHAPE);
            }
            return;
        }
    }

    pub fn value_i64(&mut self, v: i64) {
        let Some(t) = self.take_target() else {
            return;
        };
        let col_idx = self.nodes[t].col;
        let slot = (self.doc.groups[self.nodes[t].group].n - 1) as usize;
        if let ColData::Int(vec) = &mut self.doc.cols[col_idx].data {
            vec[slot] = v;
        }
        self.leaf_set(t, ShredState::Value, 0, ColTag::Unknown);
    }

    pub fn value_f64(&mut self, v: f64) {
        let Some(t) = self.take_target() else {
            return;
        };
        let col_idx = self.nodes[t].col;
        let slot = (self.doc.groups[self.nodes[t].group].n - 1) as usize;
        if let ColData::Float(vec) = &mut self.doc.cols[col_idx].data {
            vec[slot] = if v == 0.0 { 0.0 } else { v };
        }
        self.leaf_set(t, ShredState::Value, 0, ColTag::Unknown);
    }

    fn scalar_in_object(&mut self, t: usize) {
        let in_non_obj = self
            .frames
            .last()
            .is_some_and(|f| self.nodes[f.node].kind != NodeKind::Obj);
        if in_non_obj {
            let evtag = self.evtag;
            self.mark_overflow(t, ovf_flags::SHAPE, evtag);
        }
    }

    pub fn null(&mut self) {
        self.evtag = ColTag::Unknown;
        let Some(t) = self.take_target() else {
            return;
        };
        match self.nodes[t].kind {
            NodeKind::Obj => self.scalar_in_object(t),
            NodeKind::Leaf => self.leaf_set(t, ShredState::Null, 0, ColTag::JNull),
            NodeKind::List | NodeKind::Map => self.list_set(t, ShredState::Null, ColTag::JNull),
        }
    }

    fn leaf_text(&mut self, t: usize, s: &[u8]) {
        let ty = self.nodes[t].ty;
        let maxlen = self.nodes[t].maxlen;
        let col_idx = self.nodes[t].col;
        let slot = (self.doc.groups[self.nodes[t].group].n - 1) as usize;

        if !ty.is_textual() {
            let evtag = self.evtag;
            self.leaf_overflow(t, ovf_flags::TYPE, evtag);
        } else if s.len() > maxlen as usize && !self.any_length {
            let evtag = self.evtag;
            self.leaf_overflow(t, ovf_flags::LENGTH, evtag);
        } else if (self.doc.text.len() as u64) + (s.len() as u64) > u64::from(self.limits.max_bytes)
        {
            let evtag = self.evtag;
            self.leaf_overflow(t, ovf_flags::TRUNC, evtag);
        } else {
            let off = self.doc.text.len() as u32;
            self.doc.text.extend_from_slice(s);
            if let ColData::Text(spans) = &mut self.doc.cols[col_idx].data {
                spans[slot] = (off, s.len() as u32);
            }
            let kind = self.text_kind(t);
            self.leaf_set(t, ShredState::Value, 0, kind);
        }
    }

    pub fn bool_val(&mut self, b: bool) {
        self.evtag = ColTag::Boolean;
        let Some(t) = self.take_target() else {
            return;
        };
        match self.nodes[t].kind {
            NodeKind::Obj => self.scalar_in_object(t),
            NodeKind::List | NodeKind::Map => {
                self.mark_overflow(t, ovf_flags::SHAPE, ColTag::Boolean)
            }
            NodeKind::Leaf => {
                let ty = self.nodes[t].ty;
                if ty == ShredType::AsText {
                    self.leaf_text(t, if b { b"true" } else { b"false" });
                } else if ty != ShredType::Bool {
                    self.leaf_overflow(t, ovf_flags::TYPE, ColTag::Boolean);
                } else {
                    let col_idx = self.nodes[t].col;
                    let slot = (self.doc.groups[self.nodes[t].group].n - 1) as usize;
                    if let ColData::Int(vec) = &mut self.doc.cols[col_idx].data {
                        vec[slot] = i64::from(b);
                    }
                    self.leaf_set(t, ShredState::Value, 0, ColTag::Unknown);
                }
            }
        }
    }

    pub fn string(&mut self, s: &[u8]) {
        let at_root = self.at_root();
        self.evtag = ColTag::String;
        let Some(t) = self.take_target() else {
            return;
        };
        match self.nodes[t].kind {
            NodeKind::Obj => {
                if at_root {
                    self.mark_overflow(t, ovf_flags::SHAPE, ColTag::None);
                } else {
                    self.scalar_in_object(t);
                }
            }
            NodeKind::List | NodeKind::Map => {
                self.mark_overflow(t, ovf_flags::SHAPE, ColTag::String)
            }
            NodeKind::Leaf => self.leaf_text(t, s),
        }
    }

    fn leaf_number(&mut self, t: usize, text: Option<&[u8]>) {
        let ty = self.nodes[t].ty;
        if ty == ShredType::AsText
            && let Some(bytes) = text
        {
            self.leaf_text(t, bytes);
            return;
        }
        let Some(bytes) = text.filter(|_| ty.is_numeric()) else {
            self.leaf_overflow(t, ovf_flags::TYPE, ColTag::Number);
            return;
        };
        let Some(dec) = ShredDec::parse(bytes) else {
            self.leaf_overflow(t, ovf_flags::TYPE, ColTag::Number);
            return;
        };
        let col_idx = self.nodes[t].col;
        let slot = (self.doc.groups[self.nodes[t].group].n - 1) as usize;
        if ty.is_integral() {
            let Some(val) = dec
                .to_integral_mag()
                .and_then(|mag| int_fits(ty, dec.neg, mag))
            else {
                self.leaf_overflow(t, ovf_flags::RANGE, ColTag::Number);
                return;
            };
            if let ColData::Int(vec) = &mut self.doc.cols[col_idx].data {
                vec[slot] = val;
            }
        } else {
            let Some(val) = dec.to_float(bytes, ty == ShredType::Float4) else {
                self.leaf_overflow(t, ovf_flags::RANGE, ColTag::Number);
                return;
            };
            if let ColData::Float(vec) = &mut self.doc.cols[col_idx].data {
                vec[slot] = val;
            }
        }
        self.leaf_set(t, ShredState::Value, 0, ColTag::Unknown);
    }

    pub fn number_i64(&mut self, v: i64) {
        self.evtag = ColTag::Number;
        let Some(t) = self.peek_target() else {
            self.number_text(None);
            return;
        };
        if self.nodes[t].kind != NodeKind::Leaf {
            self.number_text(None);
            return;
        }
        let ty = self.nodes[t].ty;
        if ty.is_integral() {
            if let Some(fitted) = int_fits(ty, v < 0, v.unsigned_abs()) {
                self.value_i64(fitted);
            } else {
                self.number_range();
            }
        } else if ty == ShredType::Float4 {
            self.value_f64(f64::from(v as f32));
        } else if ty == ShredType::Float8 {
            self.value_f64(v as f64);
        } else if ty == ShredType::AsText {
            let s = v.to_string();
            self.number_text(Some(s.as_bytes()));
        } else {
            self.number_text(None);
        }
    }

    pub fn number_range(&mut self) {
        self.evtag = ColTag::Number;
        if let Some(t) = self.take_target() {
            self.leaf_overflow(t, ovf_flags::RANGE, ColTag::Number);
        }
    }

    pub fn number_text(&mut self, text: Option<&[u8]>) {
        self.evtag = ColTag::Number;
        let Some(t) = self.take_target() else {
            return;
        };
        match self.nodes[t].kind {
            NodeKind::Obj => self.scalar_in_object(t),
            NodeKind::List | NodeKind::Map => {
                self.mark_overflow(t, ovf_flags::SHAPE, ColTag::Number)
            }
            NodeKind::Leaf => self.leaf_number(t, text),
        }
    }

    pub fn finish(&mut self) -> Result<(), SiftError> {
        if !self.frames.is_empty() {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift shred: finished with {} containers open",
                    self.frames.len()
                ),
            });
        }
        self.ev_payload = None;
        Ok(())
    }

    pub fn shred_jsonb(&mut self, container: &JsonbContainer<'_>) -> Result<(), SiftError> {
        self.begin();
        self.walk_root_container(container, DEFAULT_MAX_DEPTH)?;
        self.finish()
    }

    pub fn shred_jsonb_varlena(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        let container = JsonbContainer::from_varlena(bytes)?;
        self.shred_jsonb(&container)
    }

    pub fn walk_root_container(
        &mut self,
        container: &JsonbContainer<'_>,
        max_depth: usize,
    ) -> Result<(), SiftError> {
        if container.is_scalar() {
            let scalar = container
                .extract_scalar()?
                .ok_or_else(|| SiftError::CorruptData {
                    msg: "jsonb scalar container missing value".to_owned(),
                    detail: String::new(),
                })?;
            return self.walk_value(scalar, 0, max_depth);
        }
        self.walk_value(JsonbValueRef::Container(*container), 0, max_depth)
    }

    fn capture_payload(&self, val: &JsonbValueRef<'_>) -> Option<Vec<u8>> {
        if !self.keep_payloads {
            return None;
        }
        let owned = match *val {
            JsonbValueRef::Null => JsonbOwned::Null,
            JsonbValueRef::Bool(b) => JsonbOwned::Bool(b),
            JsonbValueRef::String(s) => JsonbOwned::String(String::from_utf8_lossy(s).into_owned()),
            JsonbValueRef::Numeric(n) => JsonbOwned::NumericStr(n.to_decimal_string()),
            JsonbValueRef::Container(c) => JsonbOwned::RawContainer(c.as_bytes().to_vec()),
        };
        owned.to_varlena_bytes().ok()
    }

    fn walk_value(
        &mut self,
        val: JsonbValueRef<'_>,
        depth: usize,
        max_depth: usize,
    ) -> Result<(), SiftError> {
        if depth > max_depth {
            return Err(SiftError::limit(
                format!("jsonb nesting depth exceeds maximum of {max_depth}"),
                "Flatten deeply nested JSONB documents.",
            ));
        }
        self.ev_payload = self.capture_payload(&val);
        match val {
            JsonbValueRef::Null => self.null(),
            JsonbValueRef::Bool(b) => self.bool_val(b),
            JsonbValueRef::String(s) => self.string(s),
            JsonbValueRef::Numeric(num) => self.walk_pg_numeric(&num),
            JsonbValueRef::Container(c) => {
                let is_array = c.is_array();
                if !self.enter(is_array) {
                    return Ok(());
                }
                if is_array {
                    self.walk_array(&c, depth + 1, max_depth)?;
                } else {
                    self.walk_object(&c, depth + 1, max_depth)?;
                }
                self.leave();
            }
        }
        Ok(())
    }

    fn walk_array(
        &mut self,
        c: &JsonbContainer<'_>,
        depth: usize,
        max_depth: usize,
    ) -> Result<(), SiftError> {
        for elem in c.array_iter() {
            let v = elem?;
            self.walk_value(v, depth, max_depth)?;
            if self.is_full() {
                break;
            }
        }
        Ok(())
    }

    fn walk_object(
        &mut self,
        c: &JsonbContainer<'_>,
        depth: usize,
        max_depth: usize,
    ) -> Result<(), SiftError> {
        if let Some(members) = self.object_keys()
            && !members.is_empty()
            && c.len() > LOOKUP_RATIO * members.len()
        {
            let keys: Vec<Vec<u8>> = members.iter().map(|(k, _)| k.clone()).collect();
            for k in &keys {
                if let Some(v) = c.get_key(k)? {
                    let _ = self.key(k);
                    self.walk_value(v, depth, max_depth)?;
                }
            }
            return Ok(());
        }

        for entry in c.object_iter()? {
            let (k, v) = entry?;
            let act = self.key(k);
            if act == ShredKeyAction::Skip {
                continue;
            }
            self.walk_value(v, depth, max_depth)?;
            if act == ShredKeyAction::Stop {
                break;
            }
        }
        Ok(())
    }

    fn walk_pg_numeric(&mut self, num: &PgNumeric<'_>) {
        let ShredTarget::Leaf(col) = self.target() else {
            self.number_text(None);
            return;
        };
        let ty = self.spec.cols[col].ty;
        if ty.is_integral() {
            if num.dscale != 0 {
                self.number_text(None);
            } else if let Some(i) = num.to_exact_i64() {
                self.number_i64(i);
            } else {
                self.number_range();
            }
            return;
        }
        if ty.is_float() {
            let is_f4 = ty == ShredType::Float4;
            if let Some(f) = numeric_fast_float(num, is_f4) {
                self.value_f64(f);
                return;
            }
            if !is_f4 {
                let f = num.to_f64();
                if !f.is_finite() || (f8_exact_int(f) && num.to_exact_i64().is_none()) {
                    self.number_range();
                } else {
                    self.value_f64(if f == 0.0 { 0.0 } else { f });
                }
                return;
            }
            if let Some(i) = num.to_exact_i64() {
                self.value_f64(f64::from(i as f32));
                return;
            }
            let text = num.to_decimal_string();
            self.number_text(Some(text.as_bytes()));
            return;
        }
        if ty == ShredType::AsText {
            let text = num.to_decimal_string();
            self.number_text(Some(text.as_bytes()));
        } else {
            self.number_text(None);
        }
    }
}

fn numeric_fast_float(num: &PgNumeric<'_>, is_f4: bool) -> Option<f64> {
    const POWERS: [f64; 16] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    let scale = num.dscale;
    if scale > if is_f4 { 10 } else { 15 } {
        return None;
    }
    let v = num.to_exact_scaled_i64(scale)?;
    if is_f4 {
        if !(-16_777_216..=16_777_216).contains(&v) {
            return None;
        }
        Some(f64::from((v as f32) / (POWERS[usize::from(scale)] as f32)))
    } else {
        if !(-1_000_000_000_000_000..=1_000_000_000_000_000).contains(&v) {
            return None;
        }
        Some((v as f64) / POWERS[usize::from(scale)])
    }
}
