//! LUTs shared by clips and media items. A project file holds a copy for each of them; in memory
//! equal ones are a single allocation ([`share`]), and an edit's checks look at each once
//! ([`checked`]) instead of writing every copy out as JSON.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use crate::schema::{Lut, Media, Project};

/// Calls `f` on every LUT of `p` and of its nested sequences, putting what it returns in place.
fn replace(p: &mut Project, f: &mut dyn FnMut(&Arc<Lut>) -> Option<Arc<Lut>>) {
    for item in &mut p.media {
        if let Some(l) = item.input_lut.as_ref().and_then(&mut *f) {
            Arc::make_mut(item).input_lut = Some(l);
        }
        if item.nested_project.as_deref().is_some_and(any)
            && let Some(n) = Arc::make_mut(item).nested_project.as_deref_mut()
        {
            replace(n, f);
        }
    }
    p.clips.for_each_mut(|c| {
        if let Some(l) = c.color.as_ref().and_then(|c| c.lut.as_ref()).and_then(&mut *f)
            && let Some(color) = &mut c.to_mut().color
        {
            color.lut = Some(l);
        }
    });
}

fn any(p: &Project) -> bool {
    p.media.iter().any(|m| holds(m)) || p.clips.iter().any(|c| c.color.as_ref().is_some_and(|c| c.lut.is_some()))
}

fn holds(m: &Media) -> bool {
    m.input_lut.is_some() || m.nested_project.as_deref().is_some_and(any)
}

fn digest(l: &Lut) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    l.size.hash(&mut h);
    for v in l.data.iter().chain(l.curve.iter().flat_map(|c| &c.data)) {
        v.to_bits().hash(&mut h);
    }
    h.finish()
}

/// Makes equal LUTs of a project one, after it is read from a file.
pub(crate) fn share(p: &mut Project) {
    if !any(p) {
        return;
    }
    let mut seen: HashMap<u64, Vec<Arc<Lut>>> = HashMap::new();
    replace(p, &mut |l| {
        let same = seen.entry(digest(l)).or_default();
        let known = same.iter().find(|s| **s == *l).cloned();
        if known.is_none() {
            same.push(l.clone());
        }
        known
    });
}

/// `p` for the checks that read it as JSON: every LUT that is valid replaced by the smallest
/// there is, so that its samples are looked at here, once however many hold it, and not written
/// out for each. One that is not valid stays, for those checks to refuse.
pub(crate) fn checked(p: &Project) -> Cow<'_, Project> {
    if !any(p) {
        return Cow::Borrowed(p);
    }
    let mut p = p.clone();
    let mut valid = Valid::default();
    replace(&mut p, &mut |l| valid.stand_in(l));
    Cow::Owned(p)
}

/// The LUTs found valid, by address (their owners outlive this).
#[derive(Default)]
pub(crate) struct Valid(HashSet<*const Lut>);

impl Valid {
    pub(crate) fn stand_in(&mut self, l: &Arc<Lut>) -> Option<Arc<Lut>> {
        static SMALLEST: LazyLock<Arc<Lut>> = LazyLock::new(|| {
            Arc::new(Lut {
                size: 2,
                data: vec![0.0; 24],
                domain_min: None,
                domain_max: None,
                curve: None,
                extra: Default::default(),
            })
        });
        let known = self.0.contains(&Arc::as_ptr(l)) || valid(l) && self.0.insert(Arc::as_ptr(l));
        known.then(|| SMALLEST.clone())
    }
}

/// `validate::features::validate_lut` on a LUT as it is held.
fn valid(l: &Lut) -> bool {
    let samples = |d: &[f64]| d.iter().all(|v| (-4.0..=4.0).contains(v));
    let (min, max) = (l.domain_min.unwrap_or([0.0; 3]), l.domain_max.unwrap_or([1.0; 3]));
    (2..=65).contains(&l.size)
        && l.data.len() as u64 == u64::from(l.size).pow(3) * 3
        && min.iter().chain(&max).all(|v| v.abs() <= 16.0)
        && min.iter().zip(&max).all(|(a, b)| a < b)
        && l.curve.as_ref().is_none_or(|c| {
            (2..=65536).contains(&c.size) && c.data.len() as u64 == u64::from(c.size) * 3 && samples(&c.data)
        })
        && samples(&l.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::features::validate_lut;

    /// The short check says what the reference's says.
    #[test]
    fn valid_agrees_with_the_references_check() {
        let good = Lut {
            size: 2,
            data: vec![0.5; 24],
            domain_min: None,
            domain_max: None,
            curve: None,
            extra: Default::default(),
        };
        let curve = |size: u32, n: usize, v: f64| {
            Some(crate::schema::LutCurve { size, data: vec![v; n], extra: Default::default() })
        };
        let cases = [
            good.clone(),
            Lut { size: 1, data: vec![0.0; 3], ..good.clone() },
            Lut { size: 66, ..good.clone() },
            Lut { data: vec![0.5; 23], ..good.clone() },
            Lut { data: vec![4.0; 24], ..good.clone() },
            Lut { data: vec![-4.1; 24], ..good.clone() },
            Lut { data: vec![f64::NAN; 24], ..good.clone() },
            Lut { domain_min: Some([-16.0; 3]), domain_max: Some([16.0; 3]), ..good.clone() },
            Lut { domain_max: Some([16.1; 3]), ..good.clone() },
            Lut { domain_min: Some([1.0; 3]), ..good.clone() },
            Lut { domain_max: Some([f64::NAN; 3]), ..good.clone() },
            Lut { curve: curve(2, 6, 1.0), ..good.clone() },
            Lut { curve: curve(2, 5, 1.0), ..good.clone() },
            Lut { curve: curve(1, 3, 1.0), ..good.clone() },
            Lut { curve: curve(2, 6, 5.0), ..good.clone() },
            Lut { curve: curve(65537, 196_611, 0.0), ..good.clone() },
        ];
        for (i, l) in cases.iter().enumerate() {
            let json = serde_json::to_value(l).unwrap();
            assert_eq!(valid(l), validate_lut(&json, 100.0).is_ok(), "case {i}");
        }
        assert!(valid(&cases[0]) && valid(&cases[4]) && valid(&cases[7]) && valid(&cases[11]));
    }
}
