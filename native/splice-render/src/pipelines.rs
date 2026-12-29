//! The compositor's pipelines: made once for a device, whoever draws with them, and where possible
//! before a picture needs them.
//!
//! A shader is compiled when its pipeline is made. Direct3D's compiler takes from a twentieth of a
//! second for a plain layer to most of one for corrections and a grade, so nobody who has something
//! else to do should wait for it:
//!
//! * A [`Compositor`](crate::Compositor) that **waits** (an export, a test, a tool: the default)
//!   makes what is missing where it stands, and its picture is whole.
//! * One that does not ([`Compositor::set_waits`](crate::Compositor::set_waits), the monitors) asks
//!   for it and goes on: its picture is then *unfinished*
//!   ([`Compositor::unfinished`](crate::Compositor::unfinished)) and must not be shown.
//! * [`Gpu::prepare`] takes a list of what will be needed ([`Ahead`]). One thread at a time works on
//!   it; what a picture is waiting for goes first, on threads beside it.
//!
//! What could not be made is an error for whoever draws with it, and is tried again: by one that
//! waits always, by one that does not once [`PAUSE`] is over, and at once if it was only made ahead.
//!
//! The threads start when there is something to make and end when there is not. The [`Gpu`] waits for
//! them when it goes: nobody makes anything with a device that is gone for everybody else.
//!
//! Nothing is kept on disk between two starts of the program: wgpu 30 has a pipeline cache for
//! Vulkan only, and Vulkan's drivers keep one of their own already.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::composite::{AdjustKey, ShaderKey, TARGET_FORMAT};
use crate::finish::{Code, Pass};
use crate::{Error, Gpu, Result};

/// Pipelines made at the same time, at most.
const THREADS: usize = 3;
/// What waits to be made ahead, at most.
const AHEAD: usize = 512;
/// What could not be made is not tried again before, for a monitor that asks at every frame.
pub const PAUSE: Duration = Duration::from_secs(3);
/// How long the end of a [`Gpu`] waits for what is being made. A driver that does not come back
/// holds the program no longer than this.
const LEAVES: Duration = Duration::from_secs(5);

/// What a pipeline is for: everything that changes it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Want {
    /// A layer (at one of its stages).
    Layer(Box<ShaderKey>),
    /// A pass of [`crate::finish`].
    Pass(Pass, Code),
    /// An adjustment's pass.
    Adjust(AdjustKey),
    /// The last pass of an adjustment with a finish.
    AdjustFinished(Code),
    /// A pass with its own target and bindings.
    Own(Box<Own>),
}

/// A pass over the whole target, described by itself: whoever draws with it needs no place in
/// [`Want`] or [`Layouts`], nor a compositor. Its shader has `vs` and `fs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Own {
    pub label: &'static str,
    pub source: Text,
    /// What it draws into, and which channels of it.
    pub targets: Vec<(wgpu::TextureFormat, wgpu::ColorWrites)>,
    /// What each group binds. (A bind group for it is made with a layout of the same entries.)
    pub groups: Vec<Vec<wgpu::BindGroupLayoutEntry>>,
}

impl Hash for Own {
    fn hash<H: Hasher>(&self, h: &mut H) {
        // (Who has these has the same groups.)
        (&self.source, &self.targets).hash(h);
    }
}

/// A shader's text, hashed once: it is looked for again and again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Text {
    hash: u64,
    text: Arc<str>,
}

impl From<String> for Text {
    fn from(text: String) -> Text {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut h);
        Text { hash: h.finish(), text: text.into() }
    }
}

impl Hash for Text {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.hash.hash(h);
    }
}

/// The pipeline layouts, made by the first compositor (another one's are equal to them, and wgpu
/// takes equal bind group layouts of a device for the same).
pub(crate) struct Layouts {
    pub layer: wgpu::PipelineLayout,
    /// With colour tables and a backdrop.
    pub full: wgpu::PipelineLayout,
    pub finished: wgpu::PipelineLayout,
    pub adjust: wgpu::PipelineLayout,
    pub adjust_finished: wgpu::PipelineLayout,
    pub pass: wgpu::PipelineLayout,
}

/// Pipelines that will be needed, the first ones first.
#[derive(Clone, Debug, Default)]
pub struct Ahead {
    pub(crate) list: Vec<Want>,
    pub(crate) seen: HashSet<Want>,
}

impl Ahead {
    pub(crate) fn add(&mut self, want: Want) {
        if self.seen.insert(want.clone()) {
            self.list.push(want);
        }
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Why a pipeline could not be made.
struct Failed {
    why: String,
    at: Instant,
    /// Nobody was waiting for it.
    ahead: bool,
}

#[derive(Default)]
struct State {
    made: HashMap<Want, wgpu::RenderPipeline>,
    failed: HashMap<Want, Failed>,
    making: HashSet<Want>,
    /// What a picture is waiting for.
    now: VecDeque<Want>,
    /// What will be needed in a moment.
    soon: VecDeque<Want>,
    ahead: VecDeque<Want>,
    threads: usize,
    /// Those threads, and some that have ended.
    started: Vec<JoinHandle<()>>,
    /// One of them is making something ahead.
    ahead_busy: bool,
    /// So many are refused (tests).
    refuse: u64,
    /// So often a picture was left unfinished for want of one (tests).
    lacked: u64,
}

impl State {
    /// It is asked for elsewhere now.
    fn unlist(&mut self, want: &Want) {
        for list in [&mut self.now, &mut self.soon, &mut self.ahead] {
            list.retain(|w| w != want);
        }
    }
}

struct Shared {
    device: wgpu::Device,
    layouts: OnceLock<Layouts>,
    state: Mutex<State>,
    changed: Condvar,
    /// Added to every pipeline's making, ms (tests: a slow compiler).
    slow: AtomicU64,
}

/// See the module documentation. Kept by the [`Gpu`], and by nobody else.
pub(crate) struct Pipelines(Arc<Shared>);

impl Drop for Pipelines {
    /// A thread that is still at work crashes in the driver when the process ends, and in the Vulkan
    /// loader when another device is looked for (a build with debug assertions does, which gives
    /// things their names: `gpu::one_device`).
    fn drop(&mut self) {
        if !self.leave(LEAVES) {
            log::warn!("a pipeline is still being made after {} seconds", LEAVES.as_secs());
        }
    }
}

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device) -> Pipelines {
        Pipelines(Arc::new(Shared {
            device: device.clone(),
            layouts: OnceLock::new(),
            state: Mutex::default(),
            changed: Condvar::new(),
            slow: AtomicU64::new(0),
        }))
    }

    pub(crate) fn layouts(&self, make: impl FnOnce() -> Layouts) {
        self.0.layouts.get_or_init(make);
    }

    /// The pipeline, or `None` if it is not made yet and `waits` is false: it is asked for then.
    fn get(&self, want: &Want, waits: bool) -> Result<Option<wgpu::RenderPipeline>> {
        let shared = &self.0;
        let mut s = shared.lock();
        loop {
            if let Some(made) = s.made.get(want) {
                return Ok(Some(made.clone()));
            }
            let making = s.making.contains(want);
            if !waits {
                // (Whoever makes it: it is there when it is.)
                if making {
                    s.lacked += 1;
                    return Ok(None);
                }
                if let Some(f) = s.failed.get(want) {
                    if !f.ahead && f.at.elapsed() < PAUSE {
                        return Err(Error::Device(f.why.clone()));
                    }
                    s.failed.remove(want);
                }
                if !s.now.contains(want) {
                    s.unlist(want);
                    s.now.push_back(want.clone());
                    shared.start(&mut s);
                }
                // (Without a thread to make it, it is made here.)
                if s.threads > 0 {
                    s.lacked += 1;
                    return Ok(None);
                }
            }
            if making {
                s = shared.changed.wait(s).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            // (What another could not make is tried once more here.)
            s.unlist(want);
            s.making.insert(want.clone());
            drop(s);
            let made = shared.make(want);
            shared.done(&mut shared.lock(), want, &made, false);
            return made.map(Some);
        }
    }

    /// Makes one whether it is made or not (tests: how long that takes).
    #[cfg(test)]
    pub(crate) fn make(&self, want: &Want) -> Result<wgpu::RenderPipeline> {
        self.0.make(want)
    }

    /// Every thread there may be is taken: nothing is made (tests).
    #[cfg(test)]
    pub(crate) fn hold(&self, on: bool) {
        self.0.lock().threads = if on { THREADS } else { 0 };
    }

    /// Forgets all that was asked for, and waits until what is being made is made and its threads have
    /// ended. Whether they have within `limit`.
    pub(crate) fn leave(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        loop {
            let mut s = self.0.lock();
            s.now.clear();
            s.soon.clear();
            s.ahead.clear();
            let (ended, at_work): (Vec<_>, _) = s.started.drain(..).partition(JoinHandle::is_finished);
            s.started = at_work;
            ended.into_iter().for_each(|t| drop(t.join()));
            if s.started.is_empty() || Instant::now() >= until {
                return s.started.is_empty();
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[cfg(test)]
    pub(crate) fn is_making(&self) -> bool {
        !self.0.lock().making.is_empty()
    }

    /// Counts who has the device: every thread at work, besides the [`Gpu`] (tests).
    #[cfg(test)]
    pub(crate) fn threads(&self) -> std::sync::Weak<impl Sized + use<>> {
        Arc::downgrade(&self.0)
    }

    /// Whether it is made, or could not be.
    fn is_done(&self, want: &Want) -> bool {
        let s = self.0.lock();
        s.made.contains_key(want) || s.failed.contains_key(want)
    }

    fn ahead(&self, ahead: Ahead, first: bool) {
        let mut s = self.0.lock();
        for w in ahead.list {
            let listed = s.now.contains(&w) || s.soon.contains(&w) || (!first && s.ahead.contains(&w));
            let failed = s.failed.get(&w).is_some_and(|f| f.at.elapsed() < PAUSE);
            if listed || failed || s.made.contains_key(&w) || s.making.contains(&w) {
                continue;
            }
            s.unlist(&w);
            if first { &mut s.soon } else { &mut s.ahead }.push_back(w);
        }
        s.soon.truncate(AHEAD);
        s.ahead.truncate(AHEAD);
        if s.threads == 0 && !(s.soon.is_empty() && s.ahead.is_empty()) {
            self.0.start(&mut s);
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One more thread, if there may be one.
    fn start(self: &Arc<Self>, s: &mut State) {
        if s.threads >= THREADS {
            return;
        }
        let shared = self.clone();
        match std::thread::Builder::new().name("splice-pipelines".into()).spawn(move || shared.work()) {
            Ok(t) => {
                s.started.retain(|t| !t.is_finished());
                s.started.push(t);
                s.threads += 1;
            }
            Err(e) => log::warn!("no thread to make pipelines ahead: {e}"),
        }
    }

    fn work(&self) {
        loop {
            let (want, ahead) = {
                let mut s = self.lock();
                let next = match s.now.pop_front() {
                    Some(w) => Some((w, false)),
                    None if s.ahead_busy => None,
                    None => s.soon.pop_front().or_else(|| s.ahead.pop_front()).map(|w| (w, true)),
                };
                let Some((want, ahead)) = next else {
                    s.threads -= 1;
                    return;
                };
                if s.made.contains_key(&want) || !s.making.insert(want.clone()) {
                    continue;
                }
                s.ahead_busy |= ahead;
                (want, ahead)
            };
            let made = self.make(&want);
            let mut s = self.lock();
            if ahead {
                s.ahead_busy = false;
            }
            self.done(&mut s, &want, &made, ahead);
        }
    }

    fn done(&self, s: &mut State, want: &Want, made: &Result<wgpu::RenderPipeline>, ahead: bool) {
        s.making.remove(want);
        s.failed.remove(want);
        match made {
            Ok(p) => drop(s.made.insert(want.clone(), p.clone())),
            Err(e) => {
                let why = match e {
                    Error::Device(why) => why.clone(),
                    e => e.to_string(),
                };
                log::warn!("a pipeline ({}) could not be made: {why}", want.label());
                s.failed.insert(want.clone(), Failed { why, at: Instant::now(), ahead });
            }
        }
        self.changed.notify_all();
    }

    /// Makes a pipeline. What the driver's compiler refuses, or a panic in it, is an error.
    fn make(&self, want: &Want) -> Result<wgpu::RenderPipeline> {
        let slow = self.slow.load(Ordering::Relaxed);
        if slow > 0 {
            std::thread::sleep(Duration::from_millis(slow));
        }
        {
            let mut s = self.lock();
            if s.refuse > 0 {
                s.refuse -= 1;
                return Err(Error::Device("the compiler refused it".into()));
            }
        }
        let started = Instant::now();
        let made = crate::catch_panic(|| {
            let scopes = crate::convert::Scopes::on(&self.device);
            let made = want.make(&self.device, self.layouts.get());
            scopes.pop()?;
            made
        });
        log::debug!("a pipeline ({}) in {:.0} ms", want.label(), started.elapsed().as_secs_f64() * 1e3);
        made
    }
}

impl Want {
    fn label(&self) -> &'static str {
        match self {
            Want::Layer(_) => "layer",
            Want::Pass(..) => "finish",
            Want::Adjust(_) | Want::AdjustFinished(_) => "adjust",
            Want::Own(o) => o.label,
        }
    }

    pub(crate) fn source(&self) -> String {
        match self {
            Want::Layer(k) => k.source(),
            Want::Pass(p, c) => crate::finish::shader(*p, *c),
            Want::Adjust(k) => k.source(),
            Want::AdjustFinished(c) => crate::composite::adjust_finished_shader(c),
            Want::Own(o) => o.source.text.to_string(),
        }
    }

    fn make(&self, device: &wgpu::Device, layouts: Option<&Layouts>) -> Result<wgpu::RenderPipeline> {
        let layouts = || layouts.ok_or_else(|| Error::Unsupported("a pipeline before a compositor".into()));
        let own;
        let (layout, blend) = match self {
            Want::Layer(k) => k.fixed(layouts()?),
            Want::Pass(..) => (&layouts()?.pass, None),
            Want::Adjust(_) => (&layouts()?.adjust, None),
            Want::AdjustFinished(_) => (&layouts()?.adjust_finished, None),
            Want::Own(o) => {
                own = o.layout(device);
                (&own, None)
            }
        };
        let target = |format, write_mask| Some(wgpu::ColorTargetState { format, blend, write_mask });
        let targets = match self {
            Want::Own(o) => o.targets.iter().map(|(format, mask)| target(*format, *mask)).collect(),
            _ => vec![target(TARGET_FORMAT, wgpu::ColorWrites::ALL)],
        };
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(self.label()),
            source: wgpu::ShaderSource::Wgsl(self.source().into()),
        });
        Ok(device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(self.label()),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &targets,
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        }))
    }
}

impl Own {
    fn layout(&self, device: &wgpu::Device) -> wgpu::PipelineLayout {
        let label = Some(self.label);
        let group = |entries| device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label, entries });
        let groups: Vec<_> = self.groups.iter().map(|g| group(g)).collect();
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label,
            bind_group_layouts: &groups.iter().map(Some).collect::<Vec<_>>(),
            immediate_size: 0,
        })
    }
}

/// The pipelines one compositor has drawn with.
pub(crate) struct Held {
    pub map: HashMap<Want, wgpu::RenderPipeline>,
    pub waits: bool,
    /// What its picture lacks.
    pub missing: Vec<Want>,
    /// One could not be made.
    pub refused: bool,
}

impl Held {
    pub(crate) fn new() -> Held {
        Held { map: HashMap::new(), waits: true, missing: Vec::new(), refused: false }
    }

    /// (`None`: the picture is unfinished without it.)
    pub(crate) fn get(&mut self, gpu: &Gpu, want: Want) -> Result<Option<wgpu::RenderPipeline>> {
        if let Some(p) = self.map.get(&want) {
            return Ok(Some(p.clone()));
        }
        let made = gpu.pipelines.get(&want, self.waits).inspect_err(|_| self.refused = true)?;
        match &made {
            Some(p) => drop(self.map.insert(want, p.clone())),
            None => self.missing.push(want),
        }
        Ok(made)
    }

    /// Whether all that was missing is there now (or an error).
    pub(crate) fn arrived(&self, gpu: &Gpu) -> bool {
        self.missing.iter().all(|w| gpu.pipelines.is_done(w))
    }
}

impl Gpu {
    /// Has pipelines made before they are needed, after those asked for earlier (`first`: before
    /// all that were not). Returns at once.
    pub fn prepare(&self, ahead: Ahead, first: bool) {
        self.pipelines.ahead(ahead, first);
    }

    /// Forgets what was to be made ahead (a project closes). What is being made is finished.
    pub fn prepare_none(&self) {
        let mut s = self.pipelines.0.lock();
        s.soon.clear();
        s.ahead.clear();
    }

    /// Pipelines made for this device, and those asked for or being made.
    pub fn pipelines(&self) -> (usize, usize) {
        let s = self.pipelines.0.lock();
        (s.made.len(), s.making.len() + s.now.len() + s.soon.len() + s.ahead.len())
    }

    /// How often a picture that does not wait was left unfinished (tests).
    #[doc(hidden)]
    pub fn lacked(&self) -> u64 {
        self.pipelines.0.lock().lacked
    }

    /// Makes every pipeline take this much longer from now on, as a slow shader compiler does, and
    /// forgets those that are made (tests).
    #[doc(hidden)]
    pub fn slow_pipelines(&self, by: Duration) {
        let mut s = self.pipelines.0.lock();
        self.pipelines.0.slow.store(by.as_millis() as u64, Ordering::Relaxed);
        s.made.clear();
        s.failed.clear();
        s.soon.clear();
        s.ahead.clear();
    }

    /// The next `n` pipelines are refused, as by a compiler that has run out of memory (tests).
    #[doc(hidden)]
    pub fn refuse_pipelines(&self, n: u64) {
        self.pipelines.0.lock().refuse = n;
    }
}
