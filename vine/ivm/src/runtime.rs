#![warn(clippy::std_instead_of_core)]

use core::mem;
use std::time::Instant;

mod parallel;

pub mod addr;
pub mod ext;
pub mod flags;
pub mod graft;
pub mod heap;
pub mod port;
pub mod stats;
pub mod wire;
pub mod word;

pub(crate) mod allocator;
mod interact;

use ivy::{name::Table, text::parser::Parser};

use crate::{
  handle::ProgramHandle,
  host::Host,
  program::Program,
  runtime::{
    allocator::Allocator,
    ext::{ExtVal, Extrinsics},
    flags::Flags,
    port::Port,
    stats::Stats,
    wire::Wire,
  },
};

pub(crate) type Encoder<'ivm, T> =
  Box<dyn Fn(&mut Runtime<'ivm, '_>, T) -> ExtVal<'ivm> + Send + Sync + 'ivm>;

pub(crate) type ParseResult<'ivm> = Result<ProgramHandle<'ivm>, String>;

/// Side effects that can't be handled within an ExtFn but must be completed
/// before the next interaction
pub enum RuntimeInterrupt<'ivm> {
  ParseIvy { source: String, output: Wire<'ivm>, output_encoder: Encoder<'ivm, ParseResult<'ivm>> },
}

pub struct Interrupts<'ivm> {
  interrupts: Vec<RuntimeInterrupt<'ivm>>,
}

impl<'ivm> Interrupts<'ivm> {
  pub fn new() -> Self {
    Self { interrupts: Vec::new() }
  }

  pub fn push(&mut self, interrupt: RuntimeInterrupt<'ivm>) {
    self.interrupts.push(interrupt);
  }

  pub fn handle_interrupts(
    &mut self,
    rt: &mut Runtime<'ivm, '_>,
    table: &mut Table,
    host: &Host<'ivm>,
  ) {
    for interrupt in self.interrupts.drain(..) {
      match interrupt {
        RuntimeInterrupt::ParseIvy { source, output, output_encoder } => {
          let result = {
            Parser::parse(table, &source)
              .and_then(|nets| nets.to_flat_nets())
              .map(|nets| {
                let program = Program::new(host, table, &nets);
                let handle = ProgramHandle::new(host.ivm.programs.push(Box::new(program)));

                handle
              })
              .map_err(|diag| diag.to_string())
          };

          let output_val = (output_encoder)(rt, result);
          rt.link_wire(output, Port::new_ext_val(output_val));
        }
      }
    }
  }
}

pub struct Runtime<'ivm, 'ext> {
  /// Execution statistics of this runtime.
  pub stats: Stats,

  /// Error flags set during interactions.
  pub flags: Flags,

  pub(crate) extrinsics: &'ext Extrinsics<'ivm>,

  pub(crate) alloc: Allocator<'ivm>,
  pub(crate) alloc_pool: Vec<Allocator<'ivm>>,

  /// Active pairs that should be "fast" to process (generally, those which do
  /// not allocate memory).
  pub(crate) active_fast: Vec<(Port<'ivm>, Port<'ivm>)>,
  /// Active pairs that may be "slow" to process (generally, those which may
  /// allocate memory).
  pub(crate) active_slow: Vec<(Port<'ivm>, Port<'ivm>)>,

  /// Used by [`IVM::execute`].
  pub(crate) registers: Vec<Option<Port<'ivm>>>,

  pub(crate) interrupts: Interrupts<'ivm>,
}

impl<'ivm, 'ext> Runtime<'ivm, 'ext> {
  pub(crate) fn new(alloc: Allocator<'ivm>, extrinsics: &'ext Extrinsics<'ivm>) -> Self {
    Self {
      alloc,
      extrinsics,
      alloc_pool: Vec::new(),
      registers: Vec::new(),
      active_fast: Vec::new(),
      active_slow: Vec::new(),
      stats: Stats::default(),
      flags: Flags::default(),
      interrupts: Interrupts::new(),
    }
  }

  /// Normalize all nets in this IVM.
  pub fn normalize(&mut self, mut hooks: impl Hooks, _table: &mut Table, _host: &Host<'ivm>) {
    let start = hooks.now();
    loop {
      hooks.tick(&start, &mut self.stats);

      self.do_fast();

      if let Some((a, b)) = self.active_slow.pop() {
        self.interact(a, b);
      } else {
        break;
      }
    }

    hooks.end(&start, &mut self.stats);
  }

  /// Reduce all "fast" active pairs, returning the number of interactions.
  pub(crate) fn do_fast(&mut self) {
    while let Some((a, b)) = self.active_fast.pop() {
      self.interact(a, b);
    }
  }

  /// Normalize all nets in breadth-first traversal.
  ///
  /// This is useful to get the depth (longest critical path) of the computation
  /// to understand the parallelism of the program.
  pub fn normalize_breadth_first(
    &mut self,
    mut hooks: impl Hooks,
    _table: &mut Table,
    _host: &Host<'ivm>,
  ) {
    let start = hooks.now();
    let mut work = vec![];
    loop {
      hooks.tick(&start, &mut self.stats);

      mem::swap(&mut work, &mut self.active_fast);
      work.append(&mut self.active_slow);
      if work.is_empty() {
        break;
      }
      for (a, b) in work.drain(..) {
        self.interact(a, b);
      }
      self.stats.depth += 1;
    }

    hooks.end(&start, &mut self.stats);
  }
}

pub trait Hooks {
  type Instant;

  fn now(&mut self) -> Self::Instant;
  fn tick(&mut self, _start: &Self::Instant, _stats: &mut Stats);
  fn end(&mut self, _start: &Self::Instant, _stats: &mut Stats);
}

impl Hooks for () {
  type Instant = Instant;

  fn now(&mut self) -> Self::Instant {
    Instant::now()
  }

  fn tick(&mut self, _start: &Self::Instant, _stats: &mut Stats) {}

  fn end(&mut self, start: &Self::Instant, stats: &mut Stats) {
    stats.time_clock += start.elapsed();
  }
}
