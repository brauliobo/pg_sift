#[cfg(feature = "testing")]
use crate::host::bindings;
#[cfg(feature = "testing")]
use std::sync::OnceLock;

#[cfg(feature = "testing")]
#[inline]
pub fn visit_pairs(cache: &OnceLock<Vec<usize>>, pairs: &[(&[u8], &[u8])], idx: usize) {
    let map = cache.get_or_init(|| {
        pairs.iter().map(|&(d, m)| (bindings().crt.sift_resolve_resource_id)(d, m).unwrap_or(usize::MAX)).collect()
    });
    if let Some(&rid) = map.get(idx).filter(|&&r| r != usize::MAX) {
        (bindings().crt.sift_inc_resource_visit)(rid);
    }
}

#[cfg(feature = "testing")]
#[inline]
pub fn visit_dense(cache: &OnceLock<Vec<usize>>, doms: &str, spec: &str, idx: usize) {
    let map = cache.get_or_init(|| {
        let doms: Vec<&[u8]> = doms.split(' ').map(str::as_bytes).collect();
        spec.split_whitespace()
            .map(|tok| {
                tok.split_once(':')
                    .and_then(|(d, name)| {
                        let dom = doms.get(d.parse::<usize>().ok()?)?;
                        (bindings().crt.sift_resolve_resource_id)(dom, format!("{name}.visits").as_bytes())
                    })
                    .unwrap_or(usize::MAX)
            })
            .collect()
    });
    if let Some(&rid) = map.get(idx).filter(|&&r| r != usize::MAX) {
        (bindings().crt.sift_inc_resource_visit)(rid);
    }
}

#[cfg(feature = "testing")]
#[inline]
pub fn visit_sparse<const N: usize>(cache: &OnceLock<[usize; N]>, doms: &str, spec: &str, which: i32) {
    let map = cache.get_or_init(|| {
        let doms: Vec<&[u8]> = doms.split(' ').map(str::as_bytes).collect();
        let mut tbl = [usize::MAX; N];
        for tok in spec.split_whitespace() {
            let mut it = tok.split(':');
            if let (Some(id), Some(d), Some(name)) = (
                it.next().and_then(|s| s.parse::<usize>().ok()),
                it.next().and_then(|s| s.parse::<usize>().ok()),
                it.next(),
            ) && let Some(slot) = tbl.get_mut(id)
                && let Some(&dom) = doms.get(d)
            {
                *slot = (bindings().crt.sift_resolve_resource_id)(dom, format!("{name}.visits").as_bytes())
                    .unwrap_or(usize::MAX);
            }
        }
        tbl
    });
    if let Some(&rid) = usize::try_from(which).ok().and_then(|i| map.get(i)).filter(|&&r| r != usize::MAX) {
        (bindings().crt.sift_inc_resource_visit)(rid);
    }
}
