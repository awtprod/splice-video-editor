//! Running a net. What runs it is [rten](https://github.com/robertknight/rten), on the processor; nothing
//! outside this module knows that.

use std::sync::Arc;

use rten::{Dimension, Model, NodeId, RunOptions, ThreadPool, ValueOrView, ValueType};
use rten_tensor::prelude::*;
use rten_tensor::{Tensor, TensorView};

use crate::{Checked, Error};

/// The most threads that are worth it, however many the computer has.
pub const THREADS: usize = 8;

/// How many threads to give a net here: not all, so that the computer can still be used.
pub fn threads() -> usize {
    let all = std::thread::available_parallelism().map_or(4, |n| n.get());
    all.saturating_sub(2).clamp(1, THREADS)
}

/// Numbers that go into a net.
#[derive(Clone, Copy, Debug)]
pub enum Data<'a> {
    F32(&'a [f32]),
    /// (Also where the net's file says 64 bits.)
    I32(&'a [i32]),
    Bool(&'a [bool]),
}

/// An input: its numbers, the last dimension's one after another, and its shape.
#[derive(Clone, Copy, Debug)]
pub struct In<'a> {
    pub data: Data<'a>,
    pub shape: &'a [usize],
}

impl<'a> In<'a> {
    pub fn f32(data: &'a [f32], shape: &'a [usize]) -> In<'a> {
        In { data: Data::F32(data), shape }
    }

    pub fn i32(data: &'a [i32], shape: &'a [usize]) -> In<'a> {
        In { data: Data::I32(data), shape }
    }

    pub fn bool(data: &'a [bool], shape: &'a [usize]) -> In<'a> {
        In { data: Data::Bool(data), shape }
    }

    fn value(&self, name: &str) -> Result<ValueOrView<'a>, Error> {
        let count = match self.data {
            Data::F32(d) => d.len(),
            Data::I32(d) => d.len(),
            Data::Bool(d) => d.len(),
        };
        let size = self.shape.iter().try_fold(1usize, |n, d| n.checked_mul(*d));
        if size != Some(count) || count == 0 {
            return Err(wrong(format!("its input {name} is {:?} and is given {count} numbers", self.shape)));
        }
        Ok(match self.data {
            Data::F32(d) => TensorView::from_data(self.shape, d).into(),
            Data::I32(d) => TensorView::from_data(self.shape, d).into(),
            Data::Bool(d) => {
                rten::Value::from(Tensor::from_data(self.shape, d.iter().map(|b| i32::from(*b)).collect::<Vec<_>>()))
                    .into()
            }
        })
    }
}

/// An output, in the same order.
#[derive(Clone, Debug, PartialEq)]
pub struct Out {
    pub data: Vec<f32>,
    pub shape: Vec<usize>,
}

/// A net in memory.
pub struct Net {
    model: Model,
    pool: Arc<ThreadPool>,
}

fn wrong(e: impl std::fmt::Display) -> Error {
    Error::Model(e.to_string())
}

impl Net {
    /// Reads a net. It works on `threads` threads of its own, which on Linux are as patient as the thread
    /// that calls this.
    pub fn open(file: &Checked, threads: usize) -> Result<Net, Error> {
        Net::read(file.bytes()?, threads)
    }

    fn read(onnx: Vec<u8>, threads: usize) -> Result<Net, Error> {
        let model = Model::load(onnx).map_err(wrong)?;
        Ok(Net { model, pool: Arc::new(ThreadPool::with_num_threads(threads.max(1))) })
    }

    /// Runs it once: every one of its inputs by its name, and the outputs that are wanted. It cannot be
    /// stopped meanwhile.
    pub fn run(&self, inputs: &[(&str, In)], outputs: &[&str]) -> Result<Vec<Out>, Error> {
        let values = inputs.iter().map(|(name, i)| self.input(name, i)).collect::<Result<Vec<_>, _>>()?;
        for (i, id) in self.model.input_ids().iter().enumerate() {
            match values.iter().filter(|v| v.0 == *id).count() {
                1 => {}
                n => {
                    let name = self.model.node_info(*id).and_then(|n| n.name()).unwrap_or("?");
                    return Err(wrong(format!("its input {i}, {name}, is given {n} times")));
                }
            }
        }
        let find = |name: &&str| {
            let id = self.model.find_node(name).filter(|id| self.model.output_ids().contains(id));
            id.ok_or_else(|| wrong(format!("it has no output {name}")))
        };
        let wanted = outputs.iter().map(find).collect::<Result<Vec<NodeId>, _>>()?;
        self.go(values, wanted, outputs)
    }

    /// The same from and to values inside the net, by their names in its file, and with no more of its
    /// inputs than those need: for a net whose file does not give out what is wanted of it.
    pub fn run_inside(&self, inputs: &[(&str, In)], outputs: &[&str]) -> Result<Vec<Out>, Error> {
        let find = |name: &str| self.model.find_node(name).ok_or_else(|| wrong(format!("it has no value {name}")));
        let values =
            inputs.iter().map(|(name, i)| Ok((find(name)?, i.value(name)?))).collect::<Result<Vec<_>, Error>>()?;
        let wanted = outputs.iter().map(|n| find(n)).collect::<Result<Vec<_>, _>>()?;
        self.go(values, wanted, outputs)
    }

    fn go(&self, values: Vec<(NodeId, ValueOrView)>, wanted: Vec<NodeId>, names: &[&str]) -> Result<Vec<Out>, Error> {
        // (rten panics at one that is wanted twice.)
        if let Some(i) = (1..wanted.len()).find(|i| wanted[..*i].contains(&wanted[*i])) {
            return Err(wrong(format!("its output {} is wanted twice", names[i])));
        }
        let options = {
            let mut o = RunOptions::default();
            o.thread_pool = Some(self.pool.clone());
            o
        };
        let got = self.model.run(values, &wanted, Some(options)).map_err(wrong)?;
        let out = |(name, value): (&&str, rten::Value)| {
            let t: Tensor<f32> = value.try_into().map_err(|e| wrong(format!("its output {name}: {e}")))?;
            Ok(Out { shape: t.shape().to_vec(), data: t.into_data() })
        };
        names.iter().zip(got).map(out).collect()
    }

    fn input<'a>(&self, name: &str, i: &In<'a>) -> Result<(NodeId, ValueOrView<'a>), Error> {
        let id = self.model.find_node(name).filter(|id| self.model.input_ids().contains(id));
        let id = id.ok_or_else(|| wrong(format!("it has no input {name}")))?;
        let info = self.model.node_info(id);
        let kind = if matches!(i.data, Data::F32(_)) { "f32" } else { "i32" };
        if let Some(ValueType::Tensor(t)) = info.as_ref().and_then(|n| n.dtype())
            && t.to_string() != kind
        {
            return Err(wrong(format!("its input {name} takes {t}, not {kind}")));
        }
        let fits = |shape: &[Dimension]| {
            shape.len() == i.shape.len()
                && shape.iter().zip(i.shape).all(|(d, n)| !matches!(d, Dimension::Fixed(f) if f != n))
        };
        if info.and_then(|n| n.shape()).is_some_and(|s| !fits(&s)) {
            return Err(wrong(format!("its input {name} cannot be {:?}", i.shape)));
        }
        Ok((id, i.value(name)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field of a protobuf message.
    fn field(n: u8, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![n << 3 | 2];
        let mut long = bytes.len();
        while long > 127 {
            out.push(long as u8 | 128);
            long >>= 7;
        }
        out.push(long as u8);
        out.extend(bytes);
        out
    }

    /// `out = a * b`, both f32 of the shape (2, n), and `whole`, an i32 of (1), which comes back as `same`.
    fn tiny() -> Net {
        let number = |n: u8, v: u8| vec![n << 3, v];
        let node = |inputs: &[&str], out: &str, op: &str| {
            let mut n: Vec<u8> = inputs.iter().flat_map(|i| field(1, i.as_bytes())).collect();
            n.extend(field(2, out.as_bytes()));
            n.extend(field(4, op.as_bytes()));
            field(1, &n)
        };
        let value = |at: u8, name: &str, kind: u8, dims: &[Vec<u8>]| {
            let shape: Vec<u8> = dims.iter().flat_map(|d| field(1, d)).collect();
            let tensor = [number(1, kind), field(2, &shape)].concat();
            field(at, &[field(1, name.as_bytes()), field(2, &field(1, &tensor))].concat())
        };
        let two_n = [number(1, 2), field(2, b"n")];
        let graph = [
            node(&["a", "b"], "out", "Mul"),
            node(&["whole"], "same", "Identity"),
            field(2, b"tiny"),
            value(11, "a", 1, &two_n),
            value(11, "b", 1, &two_n),
            value(11, "whole", 6, &[number(1, 1)]),
            value(12, "out", 1, &two_n),
            value(12, "same", 6, &[number(1, 1)]),
        ];
        let onnx = [number(1, 8), field(7, &graph.concat()), field(8, &number(2, 17))].concat();
        Net::read(onnx, 2).unwrap()
    }

    const A: [f32; 6] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];

    #[test]
    fn a_net_is_given_its_inputs_by_name_and_gives_the_outputs_that_are_wanted() {
        let (net, b, one) = (tiny(), [10.0; 6], [7]);
        let inputs = [("b", In::f32(&b, &[2, 3])), ("whole", In::i32(&one, &[1])), ("a", In::f32(&A, &[2, 3]))];
        let out = net.run(&inputs, &["out"]).unwrap();
        assert_eq!(out, [Out { data: A.map(|a| a * 10.0).to_vec(), shape: vec![2, 3] }]);
        let bools = [inputs[0], ("whole", In::bool(&[true], &[1])), inputs[2]];
        assert_eq!(net.run(&bools, &["out"]).unwrap(), out);
    }

    #[test]
    fn values_inside_a_net_are_given_and_taken_without_the_inputs_they_do_not_need() {
        let (net, b) = (tiny(), [10.0; 6]);
        let given = [("a", In::f32(&A, &[2, 3])), ("b", In::f32(&b, &[2, 3]))];
        assert!(net.run(&given, &["out"]).is_err(), "`whole` is an input");
        assert_eq!(net.run_inside(&given, &["out"]).unwrap()[0].data, A.map(|a| a * 10.0));
        // One that the net itself works out, given: it is taken as it is.
        assert_eq!(net.run_inside(&[("out", given[0].1)], &["out"]).unwrap()[0].data, A);
        let why = |i: &[(&str, In)], o: &[&str]| net.run_inside(i, o).unwrap_err().to_string();
        assert!(why(&given, &["nothing"]).contains("no value nothing"));
        assert!(why(&[("c", given[0].1)], &["out"]).contains("no value c"));
        assert!(why(&[("a", In::f32(&A[..5], &[2, 3]))], &["out"]).contains("given 5 numbers"));
        assert!(!why(&given[..1], &["out"]).is_empty());
    }

    #[test]
    fn what_does_not_fit_is_an_error_that_says_what() {
        let net = tiny();
        let (a, b, whole) = (("a", In::f32(&A, &[2, 3])), ("b", In::f32(&A, &[2, 3])), ("whole", In::i32(&[1], &[1])));
        let why = |i: &[(&str, In)], o: &[&str]| net.run(i, o).unwrap_err().to_string();
        for (inputs, outputs, says) in [
            (vec![a, b], vec!["out"], "whole, is given 0 times"),
            (vec![a, a, b, whole], vec!["out"], "a, is given 2 times"),
            (vec![a, ("c", b.1), whole], vec!["out"], "no input c"),
            // (A name that is there, and is no input or output.)
            (vec![a, ("out", b.1), whole], vec!["out"], "no input out"),
            (vec![a, b, whole], vec!["out", "out"], "output out is wanted twice"),
            (vec![a, b, whole], vec!["nothing"], "no output nothing"),
            (vec![a, b, whole], vec!["a"], "no output a"),
            (vec![a, b, whole], vec!["same"], "output same"),
            (vec![a, ("b", In::f32(&A, &[3, 2])), whole], vec!["out"], "b cannot be [3, 2]"),
            (vec![a, ("b", In::f32(&A, &[2, 3, 1])), whole], vec!["out"], "b cannot be"),
            (vec![a, ("b", In::f32(&A[..5], &[2, 3])), whole], vec!["out"], "given 5 numbers"),
            (vec![a, ("b", In::f32(&[], &[2, 0])), whole], vec!["out"], "given 0 numbers"),
            (vec![a, ("b", In::f32(&A, &[2, usize::MAX])), whole], vec!["out"], "given 6 numbers"),
            (vec![a, ("b", In::i32(&[1; 6], &[2, 3])), whole], vec!["out"], "takes f32, not i32"),
            // Each fits by itself, and not together.
            (vec![a, ("b", In::f32(&A[..4], &[2, 2])), whole], vec!["out"], "did not work"),
        ] {
            let e = why(&inputs, &outputs);
            assert!(e.contains(says), "{e} | {says}");
        }
        assert!(Net::read(b"no net".to_vec(), 1).is_err() && Net::read(Vec::new(), 1).is_err());
    }
}
