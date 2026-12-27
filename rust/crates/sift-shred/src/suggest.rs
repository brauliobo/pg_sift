//! Pure-Rust JSONB path-suggestion trie & spec emitter (`src/col/suggest.c`).

use core::cmp::Ordering;

const WILD_KEYS: usize = 4;
const TEXT_AVG: u64 = 64;
const SHAPE_PCT: u64 = 90;
const RARE_PERMILLE: u64 = 10;
const MAX_COLS: i32 = 256;
const MAX_GROUPS: i32 = 64;
const MAX_KEY_BYTES: usize = 255;
const MAX_PREFIX_KEYS: usize = 256;
const MAX_NODES: usize = 4096;
const SIFT_SHRED_MAX_STEPS: i32 = 16;
pub const SUGGEST_MAX_SPEC_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    None,
    Scalar,
    Object,
    Array,
}

#[derive(Default)]
struct SNode {
    name: String,
    seen: u32,
    nnull: u32,
    nbool: u32,
    nint: u32,
    nfloat: u32,
    ntext: u32,
    nobj: u32,
    narr: u32,
    textbytes: u64,
    big: bool,
    kids: Vec<usize>,
    elem: Option<usize>,
}

impl core::fmt::Debug for SNode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SNode")
            .field("name", &self.name)
            .field("seen", &self.seen)
            .finish()
    }
}

/// Heap-allocated path-suggestion trie driven by JSONB sampling.
#[derive(Debug)]
pub struct SuggestTree {
    nodes: Vec<SNode>,
    root: usize,
    sink: usize,
    ncols: i32,
    ngroups: i32,
    docs: u32,
}

impl SuggestTree {
    pub fn new(ncols: i32, ngroups: i32) -> Self {
        let nodes = vec![SNode::default(), SNode::default()];
        Self {
            nodes,
            root: 0,
            sink: 1,
            ncols,
            ngroups,
            docs: 0,
        }
    }

    #[inline]
    pub const fn docs(&self) -> u32 {
        self.docs
    }

    #[inline]
    pub const fn ncols(&self) -> i32 {
        self.ncols
    }

    #[inline]
    pub const fn ngroups(&self) -> i32 {
        self.ngroups
    }

    #[inline]
    pub const fn sink(&self) -> usize {
        self.sink
    }

    pub fn begin_doc(&mut self, is_obj: bool) -> usize {
        let r = self.root;
        self.nodes[r].seen += 1;
        if is_obj {
            self.nodes[r].nobj += 1;
        } else {
            self.nodes[r].narr += 1;
        }
        self.docs += 1;
        r
    }

    #[inline]
    fn tree_full(&self, keylen: usize) -> bool {
        self.nodes.len() >= MAX_NODES || keylen > MAX_KEY_BYTES
    }

    fn alloc_node(&mut self, name: String) -> usize {
        let id = self.nodes.len();
        self.nodes.push(SNode {
            name,
            ..SNode::default()
        });
        id
    }

    pub fn kid_find(&mut self, parent: usize, key: &str, over_mem: bool) -> usize {
        if over_mem || key.is_empty() {
            return self.sink;
        }
        let mut lo = 0usize;
        let mut hi = self.nodes[parent].kids.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let kid_id = self.nodes[parent].kids[mid];
            let kname = &self.nodes[kid_id].name;
            let c = kname
                .len()
                .cmp(&key.len())
                .then_with(|| kname.as_bytes().cmp(key.as_bytes()));
            match c {
                Ordering::Equal => return kid_id,
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        if self.nodes[parent].kids.len() >= MAX_PREFIX_KEYS || self.tree_full(key.len()) {
            return self.sink;
        }
        let kid_id = self.alloc_node(key.to_owned());
        self.nodes[parent].kids.insert(lo, kid_id);
        kid_id
    }

    pub fn elem_node(&mut self, parent: usize, over_mem: bool) -> usize {
        if over_mem {
            return self.nodes[parent].elem.unwrap_or(self.sink);
        }
        if let Some(id) = self.nodes[parent].elem {
            return id;
        }
        if self.tree_full(0) {
            return self.sink;
        }
        let id = self.alloc_node(String::new());
        self.nodes[parent].elem = Some(id);
        id
    }

    /// Records one scalar or container value hit at `node`.
    /// `kind`: `0 = null`, `1 = bool`, `2 = text (val_len)`, `3 = numeric (num_str)`,
    /// `4 = object`, `5 = array`.
    pub fn record_hit(&mut self, node: usize, kind: i32, val_len: u32, num_str: &str) {
        let n = &mut self.nodes[node];
        n.seen += 1;
        match kind {
            0 => n.nnull += 1,
            1 => n.nbool += 1,
            2 => {
                n.ntext += 1;
                n.textbytes += val_len as u64;
            }
            3 => {
                let integral = !num_str.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'));
                if integral && let Ok(x) = num_str.parse::<i64>() {
                    n.nint += 1;
                    if x > i32::MAX as i64 || x < i32::MIN as i64 {
                        n.big = true;
                    }
                } else {
                    n.nfloat += 1;
                }
            }
            4 => n.nobj += 1,
            5 => n.narr += 1,
            _ => {}
        }
    }

    /// Emits the final suggested `paths` spec for `col_name` (empty string if none).
    pub fn emit_spec(&mut self, col_name: &str, max_bytes: usize) -> String {
        let mut col_prefix = String::new();
        append_key(&mut col_prefix, col_name);
        let mut out = String::new();
        let root = self.root;
        if self.shape_of(root) == Shape::Array {
            self.emit_array(root, &col_prefix, 1, max_bytes, &mut out);
        } else {
            self.emit(root, &col_prefix, false, 1, max_bytes, &mut out);
        }
        out
    }

    fn shape_of(&self, id: usize) -> Shape {
        let n = &self.nodes[id];
        let scalar = (n.nbool + n.nint + n.nfloat + n.ntext) as u64;
        let live = (n.seen - n.nnull) as u64;
        if live == 0 {
            return Shape::None;
        }
        if scalar * 100 >= live * SHAPE_PCT {
            return Shape::Scalar;
        }
        if (n.nobj as u64) * 100 >= live * SHAPE_PCT {
            return Shape::Object;
        }
        if (n.narr as u64) * 100 >= live * SHAPE_PCT {
            return Shape::Array;
        }
        Shape::None
    }

    fn scalar_type(&self, id: usize) -> &'static str {
        let n = &self.nodes[id];
        if n.ntext > 0 {
            return if n.nbool + n.nint + n.nfloat > 0 {
                "astext"
            } else {
                "text"
            };
        }
        if n.nbool > 0 {
            return if n.nint + n.nfloat > 0 {
                "astext"
            } else {
                "bool"
            };
        }
        if n.nfloat > 0 {
            return "float8";
        }
        if n.big { "int8" } else { "int4" }
    }

    fn emit_array(
        &mut self,
        id: usize,
        path: &str,
        steps: i32,
        max_bytes: usize,
        out: &mut String,
    ) {
        let Some(elem_id) = self.nodes[id].elem else {
            return;
        };
        let es = self.shape_of(elem_id);
        if steps + 1 > SIFT_SHRED_MAX_STEPS {
            return;
        }
        if es == Shape::Scalar && self.ncols < MAX_COLS {
            let item = format!("{path}[] {}", self.scalar_type(elem_id));
            if add_item(out, &item, max_bytes) {
                self.ncols += 1;
            }
        } else if es == Shape::Object
            && self.ngroups < MAX_GROUPS
            && steps + 2 <= SIFT_SHRED_MAX_STEPS
        {
            let cols = self.ncols;
            let overhead = (if out.is_empty() { 0 } else { 2 }) + path.len() + 4;
            if max_bytes <= out.len() + overhead {
                return;
            }
            let inner_budget = max_bytes - out.len() - overhead;
            let mut inner = String::new();
            self.ngroups += 1;
            self.emit(elem_id, "", true, steps + 1, inner_budget, &mut inner);
            if !inner.is_empty() && add_item(out, &format!("{path}[]{{{inner}}}"), max_bytes) {
                return;
            }
            self.ngroups -= 1;
            self.ncols = cols;
        }
    }

    fn emit(
        &mut self,
        id: usize,
        prefix: &str,
        group: bool,
        steps: i32,
        max_bytes: usize,
        out: &mut String,
    ) {
        if steps >= SIFT_SHRED_MAX_STEPS {
            return;
        }
        let kids = self.nodes[id].kids.clone();
        let mut wild = kids.len() > WILD_KEYS && !prefix.is_empty() && steps < SIFT_SHRED_MAX_STEPS;
        let mut wtype: Option<&'static str> = None;
        if wild {
            for &kid in &kids {
                let t = if self.shape_of(kid) == Shape::Scalar {
                    Some(self.scalar_type(kid))
                } else {
                    None
                };
                match (t, wtype) {
                    (None, _) => {
                        wild = false;
                        break;
                    }
                    (Some(cur), Some(prev)) if cur != prev => {
                        wild = false;
                        break;
                    }
                    (Some(cur), None) => wtype = Some(cur),
                    _ => {}
                }
            }
        }
        if wild && let Some(wt) = wtype {
            if self.ncols < MAX_COLS && add_item(out, &format!("{prefix}.* {wt}"), max_bytes) {
                self.ncols += 1;
            }
            return;
        }
        let mut sorted_kids = kids;
        sift_host::sort::sort_by(&mut sorted_kids[..], &mut |&a, &b| {
            self.nodes[b]
                .seen
                .cmp(&self.nodes[a].seen)
                .then_with(|| self.nodes[a].name.cmp(&self.nodes[b].name))
        });
        let parent_seen = self.nodes[id].seen as u64;
        for kid in sorted_kids {
            let sh = self.shape_of(kid);
            let k = &self.nodes[kid];
            if sh == Shape::None
                || k.name.is_empty()
                || ((k.seen - k.nnull) as u64) * 1000 < parent_seen * RARE_PERMILLE
                || (sh == Shape::Scalar && k.ntext > 0 && k.textbytes > (k.ntext as u64) * TEXT_AVG)
            {
                continue;
            }
            let mut path = String::new();
            if !prefix.is_empty() {
                path.push_str(prefix);
                path.push('.');
            }
            append_key(&mut path, &k.name);
            if sh == Shape::Scalar && self.ncols < MAX_COLS {
                let item = format!("{path} {}", self.scalar_type(kid));
                if add_item(out, &item, max_bytes) {
                    self.ncols += 1;
                }
            } else if sh == Shape::Object {
                self.emit(kid, &path, group, steps + 1, max_bytes, out);
            } else if sh == Shape::Array && !group {
                self.emit_array(kid, &path, steps + 1, max_bytes, out);
            }
        }
    }
}

#[inline]
fn bare_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

fn bare_key(k: &str) -> bool {
    !k.is_empty() && k.bytes().all(bare_char)
}

pub fn append_key(out: &mut String, k: &str) {
    if bare_key(k) {
        out.push_str(k);
        return;
    }
    out.push('"');
    for ch in k.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
}

fn add_item(out: &mut String, item: &str, max_bytes: usize) -> bool {
    let sep = if out.is_empty() { 0 } else { 2 };
    if out.len() + sep + item.len() > max_bytes {
        return false;
    }
    if !out.is_empty() {
        out.push_str(", ");
    }
    out.push_str(item);
    true
}
