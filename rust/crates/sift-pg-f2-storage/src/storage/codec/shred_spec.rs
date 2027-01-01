use crate::c::limit_of;
use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
pub use sift_pg_col::host::types::{
    CSiftShredColDef, CSiftShredGroupDef, CSiftShredMember, CSiftShredNode, CSiftShredSpec,
};
use sift_shred::{ShredNode, ShredSpec, SpecLimits, parse_spec_with_limits};

#[derive(Debug)]
pub struct ShredArena(());
impl ShredArena {
    pub unsafe fn current() -> Self {
        Self(())
    }
    fn slots<T: Copy>(&self, len: usize) -> Result<&mut [MaybeUninit<T>], SiftError> {
        let raw = sift_pg_base::pg::mem::alloc_typed::<T>(len.max(1), true)?;
        Ok(unsafe { sift_pg_base::guard::opt_slice_mut(raw.cast(), len.max(1)) })
    }
    fn string(&self, s: &str) -> Result<&mut [u8], SiftError> {
        let data = self.slots::<u8>(s.len() + 1)?;
        data[s.len()].write(0);
        Ok(data[..s.len()].write_copy_of_slice(s.as_bytes()))
    }
    fn node(&self, node: &ShredNode) -> Result<&mut CSiftShredNode, SiftError> {
        let elem = match &node.elem {
            Some(child) => ptr::from_mut(self.node(child)?),
            None => ptr::null_mut(),
        };
        let nmembers = node.members.len() as i32;
        let members = if node.members.is_empty() {
            ptr::null_mut()
        } else {
            let members = self.slots(node.members.len())?;
            for (slot, m) in members.iter_mut().zip(&node.members) {
                slot.write(CSiftShredMember {
                    key: self.string(&m.key)?.as_mut_ptr().cast(),
                    len: m.key.len() as i32,
                    node: self.node(&m.node)?,
                });
            }
            members.as_mut_ptr().cast()
        };
        Ok(self.slots(1)?[0].write(CSiftShredNode {
            kind: node.kind as i32,
            col: node.col as i32,
            ty: node.ty as i32,
            maxlen: node.maxlen,
            group: node.group as i32,
            pgroup: node.pgroup as i32,
            elem,
            nmembers,
            capmembers: nmembers,
            members,
        }))
    }
    fn materialize(&self, spec: &ShredSpec) -> Result<&mut CSiftShredSpec, SiftError> {
        let (ncols, ngroups) = (spec.cols.len(), spec.groups.len());
        let cols = self.slots(ncols)?;
        for (slot, c) in cols.iter_mut().zip(&spec.cols) {
            slot.write(CSiftShredColDef {
                name: self.string(&c.name)?.as_ptr().cast(),
                ty: c.ty as i32,
                group: c.group as i32,
                maxlen: c.maxlen,
                explicit_len: c.explicit_len,
            });
        }
        let groups = self.slots(ngroups)?;
        for (slot, gd) in groups.iter_mut().zip(&spec.groups) {
            let gcols = self.slots::<c_int>(ncols + 1)?;
            let children = self.slots::<c_int>(ngroups)?;
            for (dest, &index) in gcols.iter_mut().zip(&gd.cols) {
                dest.write(index as i32);
            }
            for (dest, &index) in children.iter_mut().zip(&gd.children) {
                dest.write(index as i32);
            }
            slot.write(CSiftShredGroupDef {
                name: self.string(&gd.name)?.as_ptr().cast(),
                kind: gd.kind as i32,
                parent: gd.parent.map_or(-1, |p| p as i32),
                ncols: gd.cols.len() as i32,
                cols: gcols.as_mut_ptr().cast(),
                nchildren: gd.children.len() as i32,
                children: children.as_mut_ptr().cast(),
            });
        }
        Ok(self.slots(1)?[0].write(CSiftShredSpec {
            ncols: ncols as i32,
            ngroups: ngroups as i32,
            cols: cols.as_mut_ptr().cast(),
            groups: groups.as_mut_ptr().cast(),
            canonical: self.string(&spec.canonical)?.as_mut_ptr().cast(),
            fingerprint: spec.fingerprint,
            root: self.node(&spec.root)?,
        }))
    }
    pub fn parse(&self, text: &[u8], one_level: bool) -> Result<&mut CSiftShredSpec, SiftError> {
        let s = core::str::from_utf8(text).map_err(|_| SiftError::syntax("sift shred paths: invalid UTF-8"))?;
        let def = SpecLimits::default();
        let limits = SpecLimits {
            max_spec_bytes: limit_of(c"shred_spec_bytes", def.max_spec_bytes as i64).max(1) as usize,
            max_cols: limit_of(c"shred_leaves", def.max_cols as i64).max(1) as usize,
            max_groups: limit_of(c"shred_groups", def.max_groups as i64).max(1) as usize,
            max_steps: limit_of(c"shred_steps", def.max_steps as i64).max(1) as usize,
            max_text_len: limit_of(c"shred_text", i64::from(def.max_text_len)).max(1) as u32,
        };
        let parsed = match parse_spec_with_limits(s, one_level, limits) {
            #[cfg(feature = "host-pg")]
            Err(err) if matches!(err.kind(), sift_host::SiftErrorKind::Syntax { msg } if msg.contains("expected a type after the path")) =>
            {
                const SHRED_TYPE_HINT: &str = "Name the type of every path, 'doc.id int4, doc.items[]{sku text}'; 'auto' lets the build choose the paths from the documents.";
                return Err(crate::storage::root::host::pg_sqlstate_err(*b"42601", err.to_string(), SHRED_TYPE_HINT));
            }
            other => other?,
        };
        self.materialize(&parsed)
    }
}
pub unsafe extern "C" fn sift_shred_spec_deparse(spec: *const CSiftShredSpec) -> *const c_char {
    if spec.is_null() {
        return ptr::null();
    }
    unsafe { &*spec }.canonical
}
