//! [`Chain`]: a list of things that each have an id, for putting in, changing and taking out many of
//! them without going through all of it each time.

use std::collections::HashMap;

const END: usize = usize::MAX;

pub(crate) struct Chain<T> {
    things: Vec<Option<T>>,
    /// The place in `things` of the one that comes after each.
    next: Vec<usize>,
    first: usize,
    last: usize,
    at: HashMap<String, usize>,
}

impl<T> Chain<T> {
    pub(crate) fn new(list: impl IntoIterator<Item = (String, T)>) -> Chain<T> {
        let mut out = Chain { things: Vec::new(), next: Vec::new(), first: END, last: END, at: HashMap::new() };
        for (id, thing) in list {
            out.link(out.last, id, thing);
        }
        out
    }

    pub(crate) fn get(&self, id: &str) -> Option<&T> {
        self.things[*self.at.get(id)?].as_ref()
    }

    pub(crate) fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        self.things[*self.at.get(id)?].as_mut()
    }

    pub(crate) fn set(&mut self, id: &str, thing: T) {
        if let Some(i) = self.at.get(id) {
            self.things[*i] = Some(thing);
        }
    }

    pub(crate) fn take(&mut self, id: &str) {
        if let Some(i) = self.at.remove(id) {
            self.things[i] = None;
        }
    }

    /// Puts something new after another one (`None`: first), and last when that one is not there.
    pub(crate) fn put(&mut self, after: Option<&str>, id: String, thing: T) {
        let place = after.map_or(END, |a| self.at.get(a).copied().unwrap_or(self.last));
        self.link(place, id, thing);
    }

    fn link(&mut self, after: usize, id: String, thing: T) {
        let i = self.things.len();
        let next = if after == END { &mut self.first } else { &mut self.next[after] };
        let follows = std::mem::replace(next, i);
        if follows == END {
            self.last = i;
        }
        self.next.push(follows);
        self.things.push(Some(thing));
        self.at.entry(id).or_insert(i);
    }

    pub(crate) fn into_list(mut self) -> Vec<T> {
        let mut out = Vec::with_capacity(self.things.len());
        let mut i = self.first;
        while i != END {
            out.extend(self.things[i].take());
            i = self.next[i];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_the_list_that_it_would_be_written_out() {
        let name = |n: usize| n.to_string();
        let mut plain: Vec<usize> = (0..20).collect();
        let mut chain = Chain::new(plain.iter().map(|n| (name(*n), *n)));
        let mut dice = 7usize;
        for new in 20..400 {
            dice = dice.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            let one = (dice >> 33) % new;
            match (dice >> 20) % 4 {
                0 => {
                    plain.retain(|n| *n != one);
                    chain.take(&name(one));
                }
                1 => {
                    plain.insert(0, new);
                    chain.put(None, name(new), new);
                }
                _ => {
                    let at = plain.iter().position(|n| *n == one).map_or(plain.len(), |i| i + 1);
                    plain.insert(at, new);
                    chain.put(Some(&name(one)), name(new), new);
                }
            }
            assert_eq!(chain.get(&name(one)).is_some(), plain.contains(&one));
        }
        assert_eq!(chain.into_list(), plain);
    }
}
