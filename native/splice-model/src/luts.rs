//! LUTs shared by clips and media items. A project file holds a copy for each of them; in memory
//! equal ones are a single allocation ([`share`]), and an edit's checks look at each once
//! ([`checked`]) instead of writing every copy out as JSON.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use sha2::{Digest as _, Sha256};

use crate::schema::{Clip, Extra, Lut, LutCurve, Media, Project};

/// What a LUT is replaced by (`None`: it stays).
pub(crate) type Instead<'a> = &'a mut dyn FnMut(&Arc<Lut>) -> Option<Arc<Lut>>;

/// Calls `f` on every LUT of `p` and of its nested sequences, putting what it returns in place.
pub(crate) fn replace(p: &mut Project, f: Instead) {
    p.media.iter_mut().for_each(|item| in_media(item, f));
    p.clips.for_each_mut(|c| {
        if let Some(l) = c.color.as_ref().and_then(|c| c.lut.as_ref()).and_then(&mut *f)
            && let Some(color) = &mut c.to_mut().color
        {
            color.lut = Some(l);
        }
    });
}

/// [`replace`] for a media item.
pub(crate) fn in_media(item: &mut Arc<Media>, f: Instead) {
    if let Some(l) = item.input_lut.as_ref().and_then(&mut *f) {
        Arc::make_mut(item).input_lut = Some(l);
    }
    if item.nested_project.as_deref().is_some_and(any)
        && let Some(n) = Arc::make_mut(item).nested_project.as_deref_mut()
    {
        replace(n, f);
    }
}

/// [`replace`] for a clip.
pub(crate) fn in_clip(clip: &mut Arc<Clip>, f: Instead) {
    if let Some(l) = of_clip(clip).and_then(f)
        && let Some(color) = &mut Arc::make_mut(clip).color
    {
        color.lut = Some(l);
    }
}

/// A clip's LUT.
pub(crate) fn of_clip(c: &Clip) -> Option<&Arc<Lut>> {
    c.color.as_ref()?.lut.as_ref()
}

/// Calls `f` on every LUT of `p` and of its nested sequences.
pub(crate) fn each(p: &Project, f: &mut dyn FnMut(&Arc<Lut>)) {
    p.media.iter().for_each(|m| each_of_media(m, f));
    p.clips.iter().filter_map(|c| of_clip(c)).for_each(f);
}

/// Calls `f` on every LUT of a media item.
pub(crate) fn each_of_media(m: &Media, f: &mut dyn FnMut(&Arc<Lut>)) {
    m.input_lut.iter().for_each(&mut *f);
    if let Some(n) = &m.nested_project {
        each(n, f);
    }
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

/// The field of a [`stand_in`] that says what it stands for.
const NAME: &str = "standsFor";

/// What a LUT is called where its samples are left out ([`stand_in`]): the same for equal ones, on
/// every computer.
pub(crate) fn name(l: &Arc<Lut>) -> String {
    // By address, which no other LUT gets while the weak reference is held. (And a LUT that somebody
    // holds weakly is copied before it is changed.)
    #[derive(Default)]
    struct Known {
        names: HashMap<usize, (Weak<Lut>, String)>,
        /// With so many of them it is looked which are gone.
        full: usize,
    }
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
    if let Some(name) = stands_for(l) {
        return name.to_owned();
    }
    let at = Arc::as_ptr(l) as usize;
    let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, name)) = known().names.get(&at) {
        return name.clone();
    }
    let name = content(l);
    let mut known = known();
    if known.names.len() >= known.full {
        known.names.retain(|_, (l, _)| l.strong_count() > 0);
        known.full = (known.names.len() * 2).max(64);
    }
    known.names.insert(at, (Arc::downgrade(l), name.clone()));
    name
}

/// The SHA-256 of all that is in a LUT, as text: nobody can make another one of the same name, which
/// some would then have in place of it and others not.
fn content(l: &Lut) -> String {
    let curve = l.curve.as_ref();
    let bare = curve.map(|c| LutCurve { data: Vec::new(), ..c.clone() });
    let rest = Lut { data: Vec::new(), curve: bare, extra: l.extra.clone(), ..*l };
    let mut h = Sha256::new();
    crate::change::walk(&crate::change::json(&rest), &mut |bytes| h.update(bytes));
    for samples in [Some(&l.data), curve.map(|c| &c.data)].into_iter().flatten() {
        h.update((samples.len() as u64).to_le_bytes());
        // (Minus nought is nought.)
        samples.iter().for_each(|v| h.update((v + 0.0).to_bits().to_le_bytes()));
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A LUT without its samples, which only says which one it stands for.
pub(crate) fn stand_in(l: &Arc<Lut>) -> Arc<Lut> {
    let extra = Extra::from_iter([(NAME.to_owned(), name(l).into())]);
    Arc::new(Lut { size: 0, data: Vec::new(), domain_min: None, domain_max: None, curve: None, extra })
}

/// The [`name`] of the LUT that this one stands for.
pub(crate) fn stands_for(l: &Lut) -> Option<&str> {
    if l.size == 0 { l.extra.get(NAME)?.as_str() } else { None }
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

    fn tiny(first: f64) -> Lut {
        let data = std::iter::once(first).chain([0.5; 23]).collect();
        Lut { size: 2, data, domain_min: None, domain_max: None, curve: None, extra: Default::default() }
    }

    /// The same on every computer, and another for whatever is another one.
    #[test]
    fn a_name_is_of_all_that_is_in_a_lut() {
        let named = |l: Lut| name(&Arc::new(l));
        let good = tiny(0.0);
        assert_eq!(named(good.clone()), "ebc02c38e77d7d599c0d41c5c54f6571a86860cf1b473c956dbd22a37a5b95e7");
        assert_eq!(named(tiny(-0.0)), named(good.clone()));
        let curve = |data: Vec<f64>| Some(LutCurve { size: 2, data, extra: Default::default() });
        let extra = |k: &str, v: serde_json::Value| Extra::from_iter([(k.to_owned(), v)]);
        let others = [
            tiny(1.0),
            // (Two that are alike but for one number of the curve.)
            Lut { curve: curve(vec![0.0; 6]), ..good.clone() },
            Lut { curve: curve(vec![0.0, 0.0, 0.0, 0.0, 0.0, 1.0]), ..good.clone() },
            Lut { data: good.data[..23].to_vec(), ..good.clone() },
            Lut { size: 3, ..good.clone() },
            Lut { domain_min: Some([0.0; 3]), ..good.clone() },
            // (The same numbers, but for where one list ends and the other begins.)
            Lut { data: good.data[..18].to_vec(), curve: curve(good.data[18..].to_vec()), ..good.clone() },
            Lut { data: good.data[..12].to_vec(), curve: curve(good.data[12..].to_vec()), ..good.clone() },
            // (And the same letters.)
            Lut { extra: extra("a", "b\"c".into()), ..good.clone() },
            Lut { extra: extra("a", serde_json::json!(["b", "c"])), ..good.clone() },
            Lut { extra: extra("a", serde_json::json!(["b,\"c"])), ..good.clone() },
            Lut { extra: extra("a", serde_json::json!([["b"], "c"])), ..good.clone() },
        ];
        let all: HashSet<String> = others.into_iter().chain([good]).map(named).collect();
        assert_eq!(all.len(), 13);
    }

    /// Eight times as many LUTs take about eight times as long to name, though all are held.
    #[test]
    fn many_luts_are_named_as_quickly_as_few() {
        let took = |n: usize| {
            let all: Vec<_> = (0..n).map(|i| Arc::new(tiny(i as f64 / n as f64))).collect();
            let began = std::time::Instant::now();
            all.iter().for_each(|l| assert!(!name(l).is_empty()));
            began.elapsed().as_secs_f64()
        };
        let (few, many) = (took(2_000), took(16_000));
        assert!(many < few * 30.0, "{few:.3} s and {many:.3} s");
    }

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
