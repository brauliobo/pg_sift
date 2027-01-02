use crate::abi::bm::{SIFT_CONN_MAX_CONNECTIONS, sift_r3_mcxt_current};
use crate::conn::{SiftConnSpecC, SiftConnSpecsC};
use crate::table::host_helpers::{host_free, host_strdup_bytes};
use core::ffi::CStr;
use core::ptr;
use sift_pg_base::pg::{McxtOps, McxtRef};

struct Names {
    fk: Vec<u8>,
    schema: Option<Vec<u8>>,
    table: Vec<u8>,
    key: Vec<u8>,
}

struct Decl<'a>(&'a [u8]);
impl Decl<'_> {
    fn ws(&mut self) {
        while matches!(self.0.first(), Some(b' ' | b'\t' | b'\n')) {
            self.0 = &self.0[1..];
        }
    }
    fn take(&mut self, token: &[u8]) -> bool {
        let Some(rest) = self.0.strip_prefix(token) else { return false };
        self.0 = rest;
        true
    }
    fn name(&mut self) -> Result<Vec<u8>, String> {
        if self.take(b"\"") {
            let mut name = Vec::new();
            while let Some((&b, rest)) = self.0.split_first() {
                self.0 = rest;
                if b == b'"' && !self.take(b"\"") {
                    if name.is_empty() {
                        break;
                    }
                    return Ok(name);
                }
                name.push(b);
            }
            return Err("a quoted name is not closed or is empty".into());
        }
        let start = |b: u8| b.is_ascii_alphabetic() || b == b'_' || !b.is_ascii();
        if !self.0.first().is_some_and(|&b| start(b)) {
            return Err("a name is expected here".into());
        }
        let n = self.0.iter().take_while(|&&b| start(b) || b.is_ascii_digit() || b == b'$').count();
        let (name, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(name.to_ascii_lowercase())
    }
    fn require(&mut self, token: &[u8], error: &str) -> Result<(), String> {
        self.ws();
        if !self.take(token) {
            return Err(error.into());
        }
        self.ws();
        Ok(())
    }
    fn parse(mut self) -> Result<(bool, Vec<Names>), String> {
        let automatic = self.take(b"auto:");
        let mut specs: Vec<Names> = Vec::new();
        loop {
            if specs.len() == SIFT_CONN_MAX_CONNECTIONS {
                return Err(format!("too many connections ({SIFT_CONN_MAX_CONNECTIONS} at most in an index)"));
            }
            self.ws();
            let fk = self.name()?;
            self.require(b"->", "expected '->' after the column of this index that holds the parent key")?;
            let mut table = self.name()?;
            let schema = if self.take(b".") { Some(core::mem::replace(&mut table, self.name()?)) } else { None };
            self.require(b"(", "expected '(' and the key column of the parent table after its name")?;
            let key = self.name()?;
            self.require(b")", "expected ')' after the key column: the key is one column")?;
            if specs.iter().any(|s| s.fk == fk) {
                let fk_str = core::str::from_utf8(&fk).unwrap_or("");
                return Err(format!(
                    "column \"{fk_str}\" is connected twice: one connection for each column that holds a parent key"
                ));
            }
            specs.push(Names { fk, schema, table, key });
            if self.0.is_empty() {
                return Ok((automatic, specs));
            }
            if !self.take(b";") {
                return Err("unexpected text after the connection".into());
            }
        }
    }
}

pub(crate) struct Specs<'a>(&'a mut SiftConnSpecsC);
impl<'a> Specs<'a> {
    pub(super) fn parse(text: &'a CStr) -> Result<Self, &'a CStr> {
        sift_conn_parse(text).map(Self)
    }
    pub(super) fn record(&self) -> &SiftConnSpecsC {
        self.0
    }
    pub(super) fn into_record(self) -> &'a mut SiftConnSpecsC {
        let owned = core::mem::ManuallyDrop::new(self);
        unsafe { ptr::read(&owned.0) }
    }
    pub(super) fn iter(&self) -> impl ExactSizeIterator<Item = &SiftConnSpecC> {
        self.0.c[..self.0.n as usize].iter().map(|&spec| unsafe { &*spec })
    }
}
impl Drop for Specs<'_> {
    fn drop(&mut self) {
        unsafe { sift_conn_specs_free(self.0) }
    }
}
pub fn sift_conn_parse(text: &CStr) -> Result<&mut SiftConnSpecsC, &CStr> {
    unsafe {
        let cx = McxtRef::from_raw(sift_r3_mcxt_current());
        let dup = |b: &[u8]| host_strdup_bytes(cx.as_ptr(), b);
        let (automatic, names) = Decl(text.to_bytes()).parse().map_err(|msg| {
            let p = dup(msg.as_bytes());
            if p.is_null() { c"out of memory" } else { CStr::from_ptr(p) }
        })?;
        let mut all = SiftConnSpecsC {
            n: names.len() as i32,
            automatic,
            _pad: [0; 3],
            c: [ptr::null_mut(); SIFT_CONN_MAX_CONNECTIONS],
        };
        for (slot, name) in all.c.iter_mut().zip(names) {
            let spec = SiftConnSpecC {
                fk: dup(&name.fk),
                parent_schema: name.schema.as_deref().map_or(ptr::null_mut(), dup),
                parent_table: dup(&name.table),
                parent_key: dup(&name.key),
            };
            if spec.fk.is_null()
                || spec.parent_table.is_null()
                || spec.parent_key.is_null()
                || (name.schema.is_some() && spec.parent_schema.is_null())
            {
                return Err(c"out of memory");
            }
            *slot = cx.alloc(spec).map_err(|_| c"out of memory")?;
        }
        cx.alloc(all).map_err(|_| c"out of memory")
    }
}
pub unsafe extern "C" fn sift_conn_specs_free(all: *mut SiftConnSpecsC) {
    if all.is_null() {
        return;
    }
    unsafe {
        let ar = &*all;
        for i in 0..(ar.n as usize) {
            let s = &*ar.c[i];
            host_free(s.fk);
            host_free(s.parent_schema);
            host_free(s.parent_table);
            host_free(s.parent_key);
            host_free(ar.c[i]);
        }
        host_free(all);
    }
}
pub extern "C" fn sift_conn_integer_type(typid: u32) -> bool {
    matches!(typid, 21 | 23 | 20) // INT2OID, INT4OID, INT8OID
}
