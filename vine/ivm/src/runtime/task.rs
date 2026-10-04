use std::{
  collections::{HashMap, VecDeque},
  debug_assert,
};

use vine_util::idx::RangeExt;

use crate::{
  host::ext::ExtTyRegister,
  runtime::{
    Runtime,
    ext::{ExtTyCastStatic, ExtVal},
    port::{Port, Tag},
    wire::Wire,
    word::Word,
  },
};

#[derive(Default)]
pub struct Task<'ivm> {
  /// Active pairs that should be "fast" to process (generally, those which do
  /// not allocate memory).
  pub(crate) active_fast: Vec<(Port<'ivm>, Port<'ivm>)>,
  /// Active pairs that may be "slow" to process (generally, those which may
  /// allocate memory).
  pub(crate) active_slow: Vec<(Port<'ivm>, Port<'ivm>)>,
}

impl<'ivm> Task<'ivm> {
  pub fn new() -> Self {
    Self { active_fast: Vec::new(), active_slow: Vec::new() }
  }
}

#[derive(Default)]
pub struct Tasks<'ivm>(Vec<Task<'ivm>>);

impl<'ivm> Tasks<'ivm> {
  pub fn task(&self, id: TaskId) -> Option<&Task<'ivm>> {
    self.0.get(id.0)
  }

  pub fn task_mut(&mut self, id: TaskId) -> &mut Task<'ivm> {
    if id.0 >= self.0.len() {
      self.0.resize_with(id.0 + 1, Default::default);
    }

    self.0.get_mut(id.0).unwrap()
  }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct TaskId(usize);

impl TaskId {
  pub const MAIN: Self = Self(0);
}

#[derive(Debug, Clone, Copy)]
pub struct TaskToken {
  pub id: TaskId,
}

impl<'ivm> ExtTyCastStatic<'ivm> for TaskToken {
  const COPY: bool = true;

  fn into_payload_static(value: Self) -> super::word::Word {
    Word::from_bits((value.id.0 << 3) as u64)
  }

  unsafe fn from_payload_static(payload: super::word::Word) -> Self {
    Self { id: TaskId((payload.bits() as usize) >> 3) }
  }
}

impl ExtTyRegister<'_> for TaskToken {
  type With<'x> = TaskToken;
}

pub trait TaskHandler<'ivm> {
  fn new_task(&mut self, output_wire: Wire<'ivm>) -> TaskId;
  fn poll(
    &mut self,
    parent_task: TaskId,
    polled_task: TaskId,
    budget: usize,
    output_wire: Wire<'ivm>,
  );
  fn finish_task(&mut self, task: TaskId, rt: &mut Runtime<'ivm, '_>) -> Option<ExtVal<'ivm>>;
  fn return_poll(
    &mut self,
    result: Result<ExtVal<'ivm>, TaskToken>,
    output_wire: Wire<'ivm>,
    rt: &mut Runtime<'ivm, '_>,
  );
}

pub(crate) struct SingleThrededTaskState<'ivm> {
  init: bool,

  output_wire: Option<Wire<'ivm>>,
  polls: VecDeque<(TaskId, usize, Wire<'ivm>)>,
}

impl<'ivm> SingleThrededTaskState<'ivm> {
  pub(crate) fn next_poll(&mut self) -> Option<(TaskId, usize, Wire<'ivm>)> {
    self.polls.pop_front()
  }
}

pub struct SingleThreadedTaskHandler<'ivm> {
  // only incrementing, doesn't decrese when a task finishes
  task_count: usize,

  tasks: HashMap<TaskId, SingleThrededTaskState<'ivm>>,

  encoder:
    Box<dyn Fn(&mut Runtime<'ivm, '_>, Result<ExtVal<'ivm>, TaskToken>) -> ExtVal<'ivm> + 'ivm>,
}

impl<'ivm> SingleThreadedTaskHandler<'ivm> {
  pub fn new(
    task_count: usize,
    register_poll_output: Box<
      dyn Fn(&mut Runtime<'ivm, '_>, Result<ExtVal<'ivm>, TaskToken>) -> ExtVal<'ivm> + 'ivm,
    >,
  ) -> Self {
    Self {
      task_count,
      tasks: (0..task_count)
        .iter()
        .map(|i| {
          (
            TaskId(i),
            SingleThrededTaskState { init: true, output_wire: None, polls: VecDeque::new() },
          )
        })
        .collect(),
      encoder: register_poll_output,
    }
  }

  pub(crate) fn task_state(&self, task: TaskId) -> Option<&SingleThrededTaskState<'ivm>> {
    self.tasks.get(&task)
  }

  pub(crate) fn task_state_mut(
    &mut self,
    task: TaskId,
  ) -> Option<&mut SingleThrededTaskState<'ivm>> {
    self.tasks.get_mut(&task)
  }
}

impl<'ivm> TaskHandler<'ivm> for SingleThreadedTaskHandler<'ivm> {
  fn new_task(&mut self, output_wire: Wire<'ivm>) -> TaskId {
    let index = self.task_count;
    let id = TaskId(index);

    self.task_count += 1;

    let no_duplicates = match self.tasks.get_mut(&id) {
      Some(state) => {
        if state.init {
          false
        } else {
          state.init = true;
          true
        }
      }
      None => {
        self.tasks.insert(
          id,
          SingleThrededTaskState {
            init: true,
            output_wire: Some(output_wire),
            polls: VecDeque::new(),
          },
        );
        true
      }
    };

    debug_assert!(no_duplicates);

    id
  }

  fn poll(
    &mut self,
    parent_task: TaskId,
    polled_task: TaskId,
    budget: usize,
    output_wire: Wire<'ivm>,
  ) {
    let state = self.tasks.entry(parent_task).or_insert_with(|| SingleThrededTaskState {
      init: false,
      output_wire: None,
      polls: VecDeque::with_capacity(1),
    });

    state.polls.push_back((polled_task, budget, output_wire));
  }

  fn finish_task(&mut self, task: TaskId, rt: &mut Runtime<'ivm, '_>) -> Option<ExtVal<'ivm>> {
    let state = self.tasks.remove(&task)?;

    let out = rt.follow(Port::new_wire(
      state.output_wire.expect("You can only finish a task which has an associated output wire"),
    ));

    let out_val = if out.tag() == Tag::ExtVal {
      unsafe { out.as_ext_val() }
    } else {
      panic!("task output port must be an ExtVal, but it's a {:?}", out.tag())
    };

    Some(out_val)
  }

  fn return_poll(
    &mut self,
    result: Result<ExtVal<'ivm>, TaskToken>,
    output_wire: Wire<'ivm>,
    rt: &mut Runtime<'ivm, '_>,
  ) {
    let val = (self.encoder)(rt, result);

    let p = Port::new_ext_val(val);

    rt.link_wire(output_wire, p);
  }
}
