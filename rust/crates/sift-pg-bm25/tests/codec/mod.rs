use crate::bitmap_api::*;
use crate::blob::*;
use crate::{SIFT_GROUP_SHIFT, SIFT_GRP_BYTES, SiftCur, SiftEncOpts, active_kernels};
use sift_abi::hash::{SIFT_FIB64, splitmix64};
use sift_pg_core::bm25::simd::SiftGrp;
use sift_pg_core::sys::runtime::cpu_api::SIFT_SIMD_MAX_C;
use std::ffi::CStr;
use std::ptr;

mod canon;
#[cfg(feature = "host-pg")]
mod corpus;
mod differential;
mod limited;
mod properties;
#[cfg(feature = "host-pg")]
mod seeds;

use crate::consts::SIFT_GRP_MAXTIDS as MAX_GROUP;

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        let value = splitmix64(self.0);
        self.0 = self.0.wrapping_add(SIFT_FIB64);
        value
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
    fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())]
    }
}

fn gid(tid: u64) -> u32 {
    (tid >> (16 + SIFT_GROUP_SHIFT)) as u32
}

fn isas() -> impl Iterator<Item = &'static str> {
    (0..=SIFT_SIMD_MAX_C)
        .filter(|&isa| sift_set_isa(isa) != 0)
        .map(|isa| unsafe { CStr::from_ptr(sift_isa_name(isa)) }.to_str().unwrap())
}

fn encode(tids: &[u64], tf: &[u8], bounds: &[u8], opts: SiftEncOpts) -> Vec<u8> {
    assert_eq!(tids.len(), tf.len());
    assert_eq!(tids.len(), bounds.len());
    let n = tids.len() as u32;
    let write = |out| unsafe { sift_encode(tids.as_ptr(), tf.as_ptr(), bounds.as_ptr(), n, &opts, out) };
    let size = write(ptr::null_mut());
    assert!(size <= sift_encode_bound(n));
    let mut blob = vec![0; size];
    assert_eq!(write(blob.as_mut_ptr()), size);
    assert_eq!(sift_rs_blob_n(&blob).unwrap(), n);
    blob
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Raw(&'a [u64]),
    Blob(&'a [u8]),
}
#[derive(Clone, Copy, Debug)]
enum Op {
    And,
    Or,
    Except,
}
const OPS: [Op; 3] = [Op::And, Op::Or, Op::Except];

#[repr(align(64))]
struct Scratch([u8; 2 * SIFT_GRP_BYTES]);

struct Cursor<'a> {
    raw: SiftCur<'a>,
    scratch: Box<Scratch>,
    children: Vec<Cursor<'a>>,
    pointers: Vec<*mut SiftCur<'a>>,
    input: std::marker::PhantomData<&'a [u8]>,
}
impl<'a> Cursor<'a> {
    fn empty() -> Self {
        Self {
            raw: unsafe { std::mem::zeroed() },
            scratch: Box::new(Scratch([0; 2 * SIFT_GRP_BYTES])),
            children: Vec::new(),
            pointers: Vec::new(),
            input: std::marker::PhantomData,
        }
    }
    fn open(input: Input<'a>) -> Self {
        let mut c = Self::empty();
        let buf = c.scratch.0.as_mut_ptr();
        unsafe {
            match input {
                Input::Raw(tids) => sift_cur_tids(&mut c.raw, tids.as_ptr(), tids.len() as u32, buf),
                Input::Blob(bytes) => sift_cur_blob(&mut c.raw, bytes.as_ptr(), bytes.len(), buf),
            }
        }
        c
    }
    fn join(op: Op, children: Vec<Self>) -> Self {
        let mut c = Self::empty();
        c.children = children;
        c.pointers = c.children.iter_mut().map(|kid| ptr::from_mut(&mut kid.raw)).collect();
        let n = c.pointers.len() as i32;
        let kids = c.pointers.as_mut_ptr();
        let buf = c.scratch.0.as_mut_ptr();
        unsafe {
            match op {
                Op::And => sift_cur_and(&mut c.raw, kids, n, buf),
                Op::Or => sift_cur_or(&mut c.raw, kids, n, buf),
                Op::Except => {
                    assert_eq!(n, 2);
                    sift_cur_andnot(&mut c.raw, kids, buf);
                }
            }
        }
        c
    }
    fn count(mut self) -> usize {
        unsafe { sift_cur_count(&mut self.raw) as usize }
    }
    fn seek(&mut self, target: u32) -> Option<SiftGrp> {
        unsafe { cur_seek(&mut self.raw, target).copied() }
    }
    fn next(&mut self) -> Option<SiftGrp> {
        unsafe { cur_next(&mut self.raw).copied() }
    }
}

fn join<'a>(op: Op, inputs: &[Input<'a>]) -> Cursor<'a> {
    Cursor::join(op, inputs.iter().copied().map(Cursor::open).collect())
}

fn group_tids(g: &SiftGrp, mask: Option<&[u64; 4]>, out: &mut [u64]) -> usize {
    let mask = mask.map_or(ptr::null(), |m| m.as_ptr());
    let k = active_kernels();
    let n = unsafe { (k.count_mask)(g, mask) } as usize;
    assert!(n <= MAX_GROUP && n <= out.len());
    let got = unsafe { (k.tids)(g, mask, out.as_mut_ptr()) } as usize;
    assert_eq!(got, n);
    got
}
fn ranks(src: &SiftGrp, sub: &SiftGrp, out: &mut [u32]) -> usize {
    assert!(out.len() >= MAX_GROUP);
    unsafe { (active_kernels().ranks)(src, sub, out.as_mut_ptr()) as usize }
}
