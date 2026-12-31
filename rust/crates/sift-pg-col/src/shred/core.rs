use crate::host::types::CSiftShredNode;
#[cfg(feature = "host-pg")]
use crate::shred::abi::SIFT_SHRED_FLOAT8;
use crate::shred::abi::{
    CSiftShred, CSiftShredVal, N_LEAF, N_LIST, N_MAP, N_OBJ, SIFT_SHRED_ASTEXT, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4,
    SIFT_SHRED_INT2, SIFT_SHRED_INT4, SIFT_SHRED_INT8, SIFT_SHRED_NO_KEY, SIFT_SHRED_NULL, SIFT_SHRED_OVERFLOW,
    SIFT_SHRED_OVF_KEYS, SIFT_SHRED_OVF_LENGTH, SIFT_SHRED_OVF_RANGE, SIFT_SHRED_OVF_SHAPE, SIFT_SHRED_OVF_TRUNC,
    SIFT_SHRED_OVF_TYPE, SIFT_SHRED_SKIP, SIFT_SHRED_STOP, SIFT_SHRED_TAKE, SIFT_SHRED_VALUE,
    SIFT_TEST_NO_ROOTS_STORAGE, is_numeric, is_textual,
};
use crate::views::ShredNodeView;
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::col::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_NUMBER,
    SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};
use sift_host::SiftError;
use sift_shred::ShredType;
use sift_shred::dec::{ShredDec, int_fits as shred_int_fits};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShredKeyAction {
    Skip,
    Take,
    Stop,
}

impl ShredKeyAction {
    #[inline]
    pub const fn to_c_int(self) -> c_int {
        match self {
            Self::Skip => SIFT_SHRED_SKIP,
            Self::Take => SIFT_SHRED_TAKE,
            Self::Stop => SIFT_SHRED_STOP,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShredTarget {
    None,
    Leaf(usize),
    Object(usize),
    Elem(usize),
    List(usize),
}

struct ActiveTarget<'a> {
    sh: &'a mut CSiftShred,
    node: NonNull<CSiftShredNode>,
}

impl<'a> ActiveTarget<'a> {
    #[inline]
    fn node(&self) -> &CSiftShredNode {
        // SAFETY: `self.node` comes from `self.sh.spec`, which is immutable for `'a`.
        unsafe { self.node.as_ref() }
    }

    fn set_leaf(&mut self, val: Option<CSiftShredVal>, state: u8, reason: u32, tag: u8) -> (usize, i32) {
        let (group, col) = (self.node().group as usize, self.node().col);
        self.sh.set_leaf_slot(group, col as usize, val, state, reason, tag);
        (group, col)
    }

    fn leaf_set_val(&mut self, val: CSiftShredVal, tag: u8) {
        self.set_leaf(Some(val), SIFT_SHRED_VALUE, 0, tag);
    }

    fn leaf_overflow(&mut self, reason: u32, tag: u8) -> Result<(), SiftError> {
        let (group, col) = self.set_leaf(None, SIFT_SHRED_OVERFLOW, reason, tag);
        let slot = self.sh.group(group).n - 1;
        self.sh.pay_keep_ev(self.sh.ev, col, slot, tag)
    }

    fn scalar_in_object(self) -> Result<(), SiftError> {
        if self.sh.top_frame_node().is_some_and(|top| top.raw.kind != N_OBJ) {
            let evtag = self.sh.evtag;
            return self.sh.mark_overflow_node(self.node.as_ptr().cast_const(), SIFT_SHRED_OVF_SHAPE, evtag);
        }
        Ok(())
    }

    fn leaf_text(mut self, bytes: &[u8]) -> Result<(), SiftError> {
        let (ty, maxlen) = (self.node().ty, self.node().maxlen);
        let ulen = bytes.len() as u32;
        if !is_textual(ty) {
            let evtag = self.sh.evtag;
            self.leaf_overflow(SIFT_SHRED_OVF_TYPE, evtag)
        } else if ulen > maxlen && !self.sh.any_length {
            let evtag = self.sh.evtag;
            self.leaf_overflow(SIFT_SHRED_OVF_LENGTH, evtag)
        } else if u64::from(self.sh.doc.ntext) + u64::from(ulen) > u64::from(self.sh.limits.max_bytes) {
            let evtag = self.sh.evtag;
            self.leaf_overflow(SIFT_SHRED_OVF_TRUNC, evtag)
        } else {
            let s = self.sh.append_text(bytes)?;
            let tk = if ty == SIFT_SHRED_ASTEXT && self.sh.evtag != SIFT_COLTAG_STRING {
                self.sh.evtag
            } else {
                SIFT_COLTAG_UNKNOWN
            };
            self.leaf_set_val(CSiftShredVal { s }, tk);
            Ok(())
        }
    }

    fn leaf_number(mut self, text: Option<&[u8]>) -> Result<(), SiftError> {
        let ty = self.node().ty;
        if ty == SIFT_SHRED_ASTEXT
            && let Some(bytes) = text
        {
            return self.leaf_text(bytes);
        }
        let Some(dec) = text.filter(|_| is_numeric(ty)).and_then(ShredDec::parse) else {
            let evtag = self.sh.evtag;
            return self.leaf_overflow(SIFT_SHRED_OVF_TYPE, evtag);
        };
        let bytes = text.unwrap_or(&[]);
        let val = if ty <= SIFT_SHRED_INT8 {
            dec.to_integral_mag().and_then(|mag| {
                let st = match ty {
                    SIFT_SHRED_INT2 => ShredType::Int2,
                    SIFT_SHRED_INT4 => ShredType::Int4,
                    _ => ShredType::Int8,
                };
                shred_int_fits(st, dec.neg, mag).map(|i| CSiftShredVal { i })
            })
        } else {
            dec.to_float(bytes, ty == SIFT_SHRED_FLOAT4).map(|f| CSiftShredVal { f })
        };
        if let Some(v) = val {
            self.leaf_set_val(v, SIFT_COLTAG_UNKNOWN);
            Ok(())
        } else {
            let evtag = self.sh.evtag;
            self.leaf_overflow(SIFT_SHRED_OVF_RANGE, evtag)
        }
    }
}

fn shred_scalar_target(
    sh: &mut CSiftShred,
    evtag: u8,
    on_leaf: impl FnOnce(ActiveTarget<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    sh.evtag = evtag;
    let Some(target) = sh.take_target()? else { return Ok(()) };
    match target.node().kind {
        N_OBJ => target.scalar_in_object(),
        N_LEAF => on_leaf(target),
        _ => target.sh.mark_overflow_node(target.node.as_ptr().cast_const(), SIFT_SHRED_OVF_SHAPE, evtag),
    }
}

impl CSiftShred {
    pub const fn in_row(&mut self) {
        self.docdepth = 1;
    }
    pub const fn at_root(&self) -> bool {
        self.frames_slice_len_is_docdepth() && (self.docdepth > 0 || !self.root_done)
    }
    pub const fn clear_event(&mut self) {
        self.ev = ptr::null();
    }
    #[cfg(feature = "host-pg")]
    pub fn enable_jsonb_payloads(&mut self) {
        self.pay_fn = Some(crate::shred::host::sift_shred_pay_jsonb);
    }
    #[cfg(feature = "host-pg")]
    pub fn with_recheck_limits<R>(
        &mut self,
        active: bool,
        elems: u32,
        bytes: u32,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let (saved_limits, saved_pay) = (self.limits, self.pay_fn);
        if active {
            self.limits.max_elems = saved_limits.max_elems.max(elems);
            self.limits.max_bytes = saved_limits.max_bytes.max(bytes);
            self.pay_fn = None;
        }
        let res = f(self);
        (self.limits, self.pay_fn) = (saved_limits, saved_pay);
        res
    }
    #[cfg(feature = "host-pg")]
    pub(crate) fn with_any_length<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = core::mem::replace(&mut self.any_length, true);
        let res = f(self);
        self.any_length = prev;
        res
    }
    #[cfg(feature = "host-pg")]
    pub(crate) fn with_event<R>(&mut self, jbv: &sift_pg_sys::pg::JsonbValue, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = core::mem::replace(&mut self.ev, ptr::from_ref(jbv).cast());
        let res = f(self);
        self.ev = prev;
        res
    }

    fn flag_leaves_node(&mut self, n: *const CSiftShredNode, reason: u32) {
        // SAFETY: `n` is null or a node from `self.spec`.
        let Some(nv) = (unsafe { ShredNodeView::from_raw(n) }) else {
            return;
        };
        match nv.raw.kind {
            N_LEAF => self.col_ovf_or(nv.raw.col as usize, reason),
            N_OBJ => {
                for m in nv.members {
                    self.flag_leaves_node(m.node, reason);
                }
            }
            _ => self.flag_leaves_node(nv.raw.elem, reason),
        }
    }

    fn mark_overflow_node(&mut self, n: *const CSiftShredNode, reason: u32, tag: u8) -> Result<(), SiftError> {
        // SAFETY: `n` is null or a node from `self.spec`.
        let Some(nv) = (unsafe { ShredNodeView::from_raw(n) }) else {
            return Ok(());
        };
        match nv.raw.kind {
            N_LEAF => {
                let (group, col) = (nv.raw.group as usize, nv.raw.col);
                self.set_leaf_slot(group, col as usize, None, SIFT_SHRED_OVERFLOW, reason, tag);
                let slot = self.group(group).n - 1;
                self.pay_keep_ev(self.ev, col, slot, tag)
            }
            N_OBJ => {
                for m in nv.members {
                    self.mark_overflow_node(m.node, reason, SIFT_COLTAG_NONE)?;
                }
                Ok(())
            }
            _ => {
                let (pgroup, group, elem) = (nv.raw.pgroup as usize, nv.raw.group, nv.raw.elem);
                let p = self.set_list_slot(pgroup, group as usize, SIFT_SHRED_OVERFLOW, tag);
                self.pay_keep_ev(self.ev, -(1 + group), p, tag)?;
                self.flag_leaves_node(elem, reason);
                Ok(())
            }
        }
    }

    fn top_frame_node(&self) -> Option<ShredNodeView<'_>> {
        self.frames_slice().last()?.node_view()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.frames_slice().last().is_some_and(|f| f.truncated)
    }

    #[inline]
    pub fn object_keys_count(&self) -> usize {
        self.top_frame_node().filter(|n| n.raw.kind == N_OBJ).map_or(0, |n| n.members.len())
    }

    #[inline]
    pub fn object_key(&self, i: usize) -> Option<&[u8]> {
        self.top_frame_node()?.member_key(i)
    }

    pub fn select_object_key(&mut self, i: usize) {
        let Some(f) = self.frames_slice_mut().last_mut() else { return };
        if let Some(node) = f.node_view().and_then(|nv| nv.members.get(i)).map(|m| m.node.cast_const()) {
            f.pending = node;
            f.matched += 1;
        }
    }

    pub fn peek_target(&self) -> Option<ShredNodeView<'_>> {
        let frames = self.frames_slice();
        if frames.is_empty() {
            if self.root_done {
                return None;
            }
            // SAFETY: `self.spec` root is valid for `'self`.
            return self.spec().root.map(|r| unsafe { ShredNodeView::from_ref(r) });
        }
        let f = frames.last()?;
        let nv = f.node_view()?;
        let ptr = if nv.raw.kind == N_OBJ {
            f.pending
        } else if f.truncated {
            ptr::null()
        } else {
            nv.raw.elem
        };
        // SAFETY: `ptr` is null or a node from `self.spec`.
        unsafe { ShredNodeView::from_raw(ptr) }
    }

    #[inline]
    pub fn wants_number(&self) -> bool {
        self.peek_target().is_some_and(|t| t.raw.kind == N_LEAF && is_numeric(t.raw.ty))
    }

    pub fn target(&self) -> ShredTarget {
        let Some(t) = self.peek_target() else { return ShredTarget::None };
        match t.raw.kind {
            N_LEAF => ShredTarget::Leaf(t.raw.col as usize),
            N_OBJ if self.top_frame_node().is_some_and(|n| n.raw.kind != N_OBJ) => {
                ShredTarget::Elem(t.raw.group as usize)
            }
            N_OBJ => ShredTarget::Object(t.raw.group as usize),
            _ => ShredTarget::List(t.raw.group as usize),
        }
    }

    pub fn leave(&mut self) {
        self.pop_frame_and_close();
    }

    pub fn poison(&mut self) {
        let nf = self.frames_slice().len();
        for i in (0..nf).rev() {
            let Some(nv) = self.frames_slice()[i].node_view() else { continue };
            if nv.raw.kind == N_OBJ {
                continue;
            }
            let (pgroup, group, elem) = (nv.raw.pgroup as usize, nv.raw.group as usize, nv.raw.elem.cast_const());
            self.set_list_slot(pgroup, group, SIFT_SHRED_OVERFLOW, SIFT_COLTAG_UNKNOWN);
            self.flag_leaves_node(elem, SIFT_SHRED_OVF_SHAPE);
            return;
        }
    }

    fn take_target(&mut self) -> Result<Option<ActiveTarget<'_>>, SiftError> {
        if self.frames_slice().is_empty() {
            let root = if self.root_done { ptr::null() } else { self.spec().root.map_or(ptr::null(), ptr::from_ref) };
            self.root_done = true;
            return Ok(NonNull::new(root.cast_mut()).map(|node| ActiveTarget { sh: self, node }));
        }
        let Some(&top) = self.frames_slice().last() else { return Ok(None) };
        let Some(nv) = top.node_view() else { return Ok(None) };
        let (kind, group, pgroup, elem) = (nv.raw.kind, nv.raw.group, nv.raw.pgroup, nv.raw.elem.cast_const());
        if kind == N_OBJ {
            if let Some(f) = self.frames_slice_mut().last_mut() {
                f.pending = ptr::null();
            }
            return Ok(NonNull::new(top.pending.cast_mut()).map(|node| ActiveTarget { sh: self, node }));
        }
        if top.truncated {
            return Ok(None);
        }
        if self.doc.nelems >= self.limits.max_elems {
            let p = self.set_list_slot(pgroup as usize, group as usize, SIFT_SHRED_OVERFLOW, top.evtag);
            self.pay_keep_ev(top.ev, -(1 + group), p, top.evtag)?;
            self.flag_leaves_node(elem, SIFT_SHRED_OVF_TRUNC);
            if let Some(f) = self.frames_slice_mut().last_mut() {
                f.truncated = true;
            }
            return Ok(None);
        }
        self.doc.nelems += 1;
        self.open_element(group as usize, top.keyid)?;
        if top.keyid == SIFT_SHRED_NO_KEY {
            let evtag = self.evtag;
            self.mark_overflow_node(elem, SIFT_SHRED_OVF_KEYS, evtag)?;
            return Ok(None);
        }
        Ok(NonNull::new(elem.cast_mut()).map(|node| ActiveTarget { sh: self, node }))
    }

    pub fn begin(&mut self) -> Result<(), SiftError> {
        self.reset_doc()
    }

    pub fn key(&mut self, key: &[u8]) -> Result<ShredKeyAction, SiftError> {
        let Some(&top) = self.frames_slice().last() else { return Ok(ShredKeyAction::Skip) };
        let Some(nv) = top.node_view() else { return Ok(ShredKeyAction::Skip) };
        if nv.raw.kind == N_MAP {
            let id = self.intern_key(key)?;
            if let Some(f) = self.frames_slice_mut().last_mut() {
                f.keyid = id;
            }
            return Ok(ShredKeyAction::Take);
        }
        let nm = nv.members.len() as u32;
        let found = if (top.matched as usize) < nv.members.len() && nv.member_key(top.matched as usize) == Some(key) {
            Some(&nv.members[top.matched as usize])
        } else {
            nv.find_member(key)
        };
        let Some(mr_node) = found.map(|m| m.node.cast_const()) else { return Ok(ShredKeyAction::Skip) };
        let Some(f) = self.frames_slice_mut().last_mut() else { return Ok(ShredKeyAction::Skip) };
        f.pending = mr_node;
        f.matched += 1;
        Ok(if f.matched == nm { ShredKeyAction::Stop } else { ShredKeyAction::Take })
    }

    pub fn enter(&mut self, is_array: bool) -> Result<bool, SiftError> {
        self.evtag = if is_array { SIFT_COLTAG_ARRAY } else { SIFT_COLTAG_OBJECT };
        let Some(target) = self.take_target()? else { return Ok(false) };
        let node_ptr = target.node.as_ptr().cast_const();
        let (kind, pgroup, group) = (target.node().kind, target.node().pgroup as usize, target.node().group as usize);
        if kind == N_LEAF || (kind == N_LIST) != is_array {
            let evtag = target.sh.evtag;
            target.sh.mark_overflow_node(node_ptr, SIFT_SHRED_OVF_SHAPE, evtag)?;
            return Ok(false);
        }
        if kind != N_OBJ {
            target.sh.set_list_slot(pgroup, group, SIFT_SHRED_VALUE, SIFT_COLTAG_UNKNOWN);
        }
        target.sh.push_frame_node(node_ptr)?;
        Ok(true)
    }

    #[cfg(feature = "host-pg")]
    fn value_scalar(&mut self, val: CSiftShredVal) -> Result<(), SiftError> {
        if let Some(mut target) = self.take_target()? {
            target.leaf_set_val(val, SIFT_COLTAG_UNKNOWN);
        }
        Ok(())
    }

    #[cfg(feature = "host-pg")]
    pub fn value_i64(&mut self, v: i64) -> Result<(), SiftError> {
        self.value_scalar(CSiftShredVal { i: v })
    }

    #[cfg(feature = "host-pg")]
    pub fn value_f64(&mut self, v: f64) -> Result<(), SiftError> {
        self.value_scalar(CSiftShredVal { f: v })
    }

    pub fn null(&mut self) -> Result<(), SiftError> {
        self.evtag = SIFT_COLTAG_UNKNOWN;
        let Some(target) = self.take_target()? else { return Ok(()) };
        let (kind, group, pgroup, col) = (
            target.node().kind,
            target.node().group as usize,
            target.node().pgroup as usize,
            target.node().col as usize,
        );
        match kind {
            N_OBJ => target.scalar_in_object(),
            N_LEAF => {
                target.sh.set_leaf_slot(group, col, None, SIFT_SHRED_NULL, 0, SIFT_COLTAG_JNULL);
                Ok(())
            }
            _ => {
                target.sh.set_list_slot(pgroup, group, SIFT_SHRED_NULL, SIFT_COLTAG_JNULL);
                Ok(())
            }
        }
    }

    pub fn bool_val(&mut self, b: bool) -> Result<(), SiftError> {
        shred_scalar_target(self, SIFT_COLTAG_BOOLEAN, |mut target| match target.node().ty {
            SIFT_SHRED_ASTEXT => target.leaf_text(if b { b"true" } else { b"false" }),
            SIFT_SHRED_BOOL => {
                target.leaf_set_val(CSiftShredVal { i: i64::from(b) }, SIFT_COLTAG_UNKNOWN);
                Ok(())
            }
            _ => target.leaf_overflow(SIFT_SHRED_OVF_TYPE, SIFT_COLTAG_BOOLEAN),
        })
    }

    pub fn string(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        let at_root = self.at_root();
        self.evtag = SIFT_COLTAG_STRING;
        let Some(target) = self.take_target()? else { return Ok(()) };
        match target.node().kind {
            N_OBJ if !SIFT_TEST_NO_ROOTS_STORAGE.load(Ordering::Relaxed) && at_root => {
                target.sh.mark_overflow_node(target.node.as_ptr().cast_const(), SIFT_SHRED_OVF_SHAPE, SIFT_COLTAG_NONE)
            }
            N_OBJ => target.scalar_in_object(),
            N_LEAF => target.leaf_text(bytes),
            _ => target.sh.mark_overflow_node(
                target.node.as_ptr().cast_const(),
                SIFT_SHRED_OVF_SHAPE,
                SIFT_COLTAG_STRING,
            ),
        }
    }

    #[cfg(feature = "host-pg")]
    pub fn number_range(&mut self) -> Result<(), SiftError> {
        self.evtag = SIFT_COLTAG_NUMBER;
        if let Some(mut target) = self.take_target()? {
            target.leaf_overflow(SIFT_SHRED_OVF_RANGE, SIFT_COLTAG_NUMBER)?;
        }
        Ok(())
    }

    pub fn number(&mut self, text: Option<&[u8]>) -> Result<(), SiftError> {
        shred_scalar_target(self, SIFT_COLTAG_NUMBER, |target| target.leaf_number(text))
    }

    #[cfg(feature = "host-pg")]
    pub fn number_i64(&mut self, v: i64) -> Result<(), SiftError> {
        let peek = self.peek_target().map(|n| (n.raw.kind, n.raw.ty));
        self.evtag = SIFT_COLTAG_NUMBER;
        match peek {
            Some((N_LEAF, ty)) if (SIFT_SHRED_INT2..=SIFT_SHRED_INT8).contains(&ty) => {
                let st = match ty {
                    SIFT_SHRED_INT2 => ShredType::Int2,
                    SIFT_SHRED_INT4 => ShredType::Int4,
                    _ => ShredType::Int8,
                };
                if let Some(iv) = shred_int_fits(st, v < 0, v.unsigned_abs()) {
                    self.value_i64(iv)
                } else {
                    self.number_range()
                }
            }
            Some((N_LEAF, SIFT_SHRED_FLOAT4)) => self.value_f64(f64::from(v as f32)),
            Some((N_LEAF, SIFT_SHRED_FLOAT8)) => self.value_f64(v as f64),
            _ => self.number(None),
        }
    }

    pub fn finish(&self) -> Result<(), SiftError> {
        let nf = self.frames_slice().len();
        if nf != 0 {
            return Err(SiftError::invariant(format!("sift shred: finished with {nf} containers open")));
        }
        Ok(())
    }
}
