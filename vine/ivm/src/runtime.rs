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
pub mod task;
pub mod wire;
pub mod word;

pub(crate) mod allocator;
mod interact;

use ivy::name::Table;

use crate::{
  handle::{GraftHandle, ProgramHandle},
  host::Host,
  runtime::{
    allocator::Allocator, ext::Extrinsics, flags::Flags, port::Port, stats::Stats, task::Task,
  },
};

//pub(crate) type Encoder<'ivm, T> = Box<dyn Fn(&mut Runtime<'ivm, '_>, T) ->
// ExtVal<'ivm> + Send + Sync + 'ivm>;

pub(crate) type ParseResult<'ivm> = Result<ProgramHandle<'ivm>, String>;
pub(crate) type ResolveResult<'ivm> = Result<GraftHandle<'ivm>, String>;

/// Side effects that can't be handled within an ExtFn but must be completed
/// before the next interaction.
pub type Trap<'ivm> = Box<ExternalTrapEffect<'ivm>>;

pub(crate) type ExternalTrapEffect<'ivm> =
  dyn FnOnce(&mut Table, &Host<'ivm>) -> Box<InternalTrapEffect<'ivm>> + Send + Sync + 'ivm;
pub(crate) type InternalTrapEffect<'ivm> = dyn FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm;

/// Queue of side effects that can't be handled within an ExtFn but must be
/// completed before the next interaction through deferring calculations to the
/// main thread.
pub struct Traps<'ivm> {
  trap_queue: Vec<Trap<'ivm>>,
}

impl<'ivm> Traps<'ivm> {
  pub fn new() -> Self {
    Self { trap_queue: Vec::new() }
  }

  pub fn run<
    E: FnOnce(&mut Table, &Host<'ivm>) -> I + Send + Sync + 'ivm,
    I: FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm,
  >(
    &mut self,
    f: E,
  ) {
    self.trap_queue.push(Box::new(|t, h| Box::new(f(t, h))));
  }

  fn pop(
    &mut self,
  ) -> Option<
    Box<
      dyn FnOnce(
          &mut Table,
          &Host<'ivm>,
        ) -> Box<dyn FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm>
        + Send
        + Sync
        + 'ivm,
    >,
  > {
    self.trap_queue.pop()
  }

  pub fn trap_queue_mut(&mut self) -> &mut Vec<Trap<'ivm>> {
    &mut self.trap_queue
  }

  pub fn trap_queue(
    &self,
  ) -> &[Box<
    dyn FnOnce(
        &mut Table,
        &Host<'ivm>,
      ) -> Box<dyn FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm>
      + Send
      + Sync
      + 'ivm,
  >] {
    &self.trap_queue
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

  pub(crate) tasks: Vec<Task<'ivm>>,
  pub(crate) current_task: usize,

  pub(crate) next_task: Option<(usize, usize)>,

  /// Used by [`IVM::execute`].
  pub(crate) registers: Vec<Option<Port<'ivm>>>,

  pub(crate) traps: Traps<'ivm>,
}

impl<'ivm, 'ext> Runtime<'ivm, 'ext> {
  fn handle_traps(&mut self, table: &mut Table, host: &Host<'ivm>) {
    while let Some(external) = self.traps.pop() {
      let internal = (external)(table, host);
      internal(self)
    }
  }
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

      tasks: vec![Task { active_fast: Vec::new(), active_slow: Vec::new() }],
      current_task: 0,

      next_task: None,

      stats: Stats::default(),
      flags: Flags::default(),
      traps: Traps::new(),
    }
  }

  pub(crate) fn set_task(&mut self, task: usize) {
    debug_assert!(
      self.tasks[self.current_task].active_fast.is_empty()
        && self.tasks[self.current_task].active_slow.is_empty()
    );
    self.tasks[self.current_task].active_fast = mem::take(&mut self.active_fast);
    self.tasks[self.current_task].active_slow = mem::take(&mut self.active_slow);

    self.current_task = task;
    self.active_fast = mem::take(&mut self.tasks[self.current_task].active_fast);
    self.active_slow = mem::take(&mut self.tasks[self.current_task].active_slow);
  }

  /// Normalize all nets in this IVM.
  pub fn normalize(&mut self, mut hooks: impl Hooks, table: &mut Table, host: &Host<'ivm>) {
    let start = hooks.now();

    let mut task_stack: Vec<(usize, Option<usize>)> = Vec::new();
    let mut budget: Option<usize> = None;

    'main: loop {
      hooks.tick(&start, &mut self.stats);

      while !self.active_fast.is_empty() {
        if let Some(current_budget) = &mut budget {
          if *current_budget == 0 {
            let (old_task, old_budget) = task_stack.pop().unwrap();
            self.set_task(old_task);
            budget = old_budget;
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = self.active_fast.pop().unwrap();
        self.interact(a, b);

        if let Some((task, task_budget)) = self.next_task.take() {
          task_stack.push((self.current_task, budget));
          self.set_task(task);
          budget = Some(task_budget);
          continue 'main;
        }

        self.handle_traps(table, host);
      }

      if !self.active_slow.is_empty() {
        if let Some(current_budget) = &mut budget {
          if *current_budget == 0 {
            let (old_task, old_budget) = task_stack.pop().unwrap();
            self.set_task(old_task);
            budget = old_budget;
            continue;
          }
          *current_budget -= 1;
        }

        let (a, b) = self.active_slow.pop().unwrap();

        self.interact(a, b);

        if let Some((task, task_budget)) = self.next_task.take() {
          task_stack.push((self.current_task, budget));
          self.set_task(task);
          budget = Some(task_budget);
          continue 'main;
        }

        self.handle_traps(table, host);
      } else {
        let Some((old_task, old_budget)) = task_stack.pop() else {
          break 'main;
        };

        self.set_task(old_task);
        budget = old_budget;
        continue 'main;
      }
    }

    hooks.end(&start, &mut self.stats);
  }

  /// Normalize all nets in breadth-first traversal.
  ///
  /// This is useful to get the depth (longest critical path) of the computation
  /// to understand the parallelism of the program.
  pub fn normalize_breadth_first(
    &mut self,
    mut hooks: impl Hooks,
    table: &mut Table,
    host: &Host<'ivm>,
  ) {
    let start = hooks.now();
    let mut work = vec![];

    let mut task_stack: Vec<(usize, Option<usize>)> = Vec::new();
    let mut budget: Option<usize> = None;

    'main: loop {
      hooks.tick(&start, &mut self.stats);

      mem::swap(&mut work, &mut self.active_fast);
      work.append(&mut self.active_slow);
      if work.is_empty() {
        let Some((old_task, old_budget)) = task_stack.pop() else {
          break 'main;
        };

        self.set_task(old_task);
        budget = old_budget;
        continue 'main;
      }
      while let Some((a, b)) = work.pop() {
        if let Some(current_budget) = &mut budget {
          if *current_budget == 0 {
            let (old_task, old_budget) = task_stack.pop().unwrap();
            mem::swap(&mut work, &mut self.active_slow);
            self.set_task(old_task);
            budget = old_budget;
            continue 'main;
          }
          *current_budget -= 1;
        }

        self.interact(a, b);

        if let Some((task, task_budget)) = self.next_task.take() {
          task_stack.push((self.current_task, budget));
          mem::swap(&mut work, &mut self.active_slow);
          self.set_task(task);
          budget = Some(task_budget);
          continue 'main;
        }

        self.handle_traps(table, host);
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
