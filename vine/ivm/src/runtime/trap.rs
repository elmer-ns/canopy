use std::{marker::PhantomData, println, sync::Arc};

use ivy::name::Table;

use crate::{
  host::{
    Host,
    ext::{ExtFn, ExtInputs, ExtOutputs, Live, error},
  },
  runtime::{Runtime, channel::Channels, task::TaskHandler},
};

/// Side effects that can't be handled within an ExtFn but must be completed
/// before the next interaction.
pub struct Trap<'ivm>(pub Box<ExternalTrapFn<'ivm>>);

pub type ExternalTrapFn<'ivm> = dyn for<'a, 'b, 'c, 'd> FnOnce(
    &'a mut Table,
    &'b Host<'ivm>,
    &'c mut dyn TaskHandler<'ivm>,
    &'d mut Channels<'ivm>,
  ) -> Box<InternaTrapFn<'ivm>>
  + 'ivm
  + Send
  + Sync;

pub type InternaTrapFn<'ivm> = dyn FnOnce(&mut Runtime<'ivm, '_>) + 'ivm + Send + Sync;

/*pub trait ExternalTrapFn<'ivm>: Live<'ivm> {
  fn run(
    &self,
    table: &mut Table,
    host: &Host<'ivm>,
    task_handler: &mut dyn TaskHandler<'ivm>,
    channels: &mut Channels<'ivm>,
  ) -> Box<dyn InternalHostTrapFn<'ivm>>;
}

impl<'ivm, F> ExternalTrapFn<'ivm> for F
where
  F: Live<'ivm>
    + Fn(
      &mut Table,
      &Host<'ivm>,
      &mut dyn TaskHandler<'ivm>,
      &mut Channels<'ivm>,
    ) -> Box<dyn InternalHostTrapFn<'ivm> + 'ivm>,
{
  fn run(
    &self,
    table: &mut Table,
    host: &Host<'ivm>,
    task_handler: &mut dyn TaskHandler<'ivm>,
    channels: &mut Channels<'ivm>,
  ) -> Box<dyn InternalHostTrapFn<'ivm>> {
    self(table, host, task_handler, channels)
  }
}*/

/*pub trait InternalHostTrapFn<'ivm>: Live<'ivm> {
  fn run(&self, rt: &mut Runtime<'ivm, '_>);
}

impl<'ivm, F: Live<'ivm> + Fn(&mut Runtime<'ivm, '_>)> InternalHostTrapFn<'ivm> for F {
  fn run(&self, rt: &mut Runtime<'ivm, '_>) {
    self(rt)
  }
}*/

/*pub(crate) type ExternalHostTrapFn<'ivm> = dyn FnOnce(
  &mut Table,
  &Host<'ivm>,
  &mut dyn TaskHandler<'ivm>,
  &mut Channels<'ivm>,
) -> Box<InternalHostTrapFn<'ivm>>
+ Send
+ Sync
+ 'ivm;*/
/*pub(crate) type InternalHostTrapFn<'ivm> = dyn FnOnce(&mut Runtime<'ivm, '_>)
+ Send + Sync + 'ivm;*/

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

  pub fn host_fn<
    E: FnOnce(&mut Table, &Host<'ivm>, &mut dyn TaskHandler<'ivm>, &mut Channels<'ivm>) -> I
      + Send
      + Sync
      + 'ivm,
    I: FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm,
  >(
    &mut self,
    f: E,
  ) {
    self.trap_queue.push(Trap(Box::new(|table, host, handler, channels| {
      Box::new(f(table, host, handler, channels))
    })));
  }

  pub fn trap_queue_mut(&mut self) -> &mut Vec<Trap<'ivm>> {
    &mut self.trap_queue
  }

  pub fn trap_queue(&self) -> &[Trap<'ivm>] {
    &self.trap_queue
  }

  pub fn is_empty(&self) -> bool {
    self.trap_queue.is_empty()
  }
}

pub struct ExtOnlyTrapFn<I, O, IW, OW>(PhantomData<(I, O, IW, OW)>);

impl<
  'ivm,
  const IN: usize,
  const ON: usize,
  I: ExtInputs<'ivm, IN, IW> + Live<'ivm>,
  IW,
  O: ExtOutputs<'ivm, ON, OW> + Live<'ivm>,
  OW,
  F,
> ExtFn<'ivm, IN, ON, ExtOnlyTrapFn<I, O, IW, OW>> for F
where
  F: Fn(I, &mut Table, &Host<'ivm>, &mut dyn TaskHandler<'ivm>, &mut Channels<'ivm>) -> O
    + Send
    + Sync
    + 'ivm,
{
  fn register(
    self,
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm, IN, ON, I, IW, O, OW, F>
  + Live<'ivm>
  + Fn(&mut Runtime<'ivm, '_>, [super::ext::ExtVal<'ivm>; IN], [super::wire::Wire<'ivm>; ON]) {
    let handle_inputs = I::register(host, table);
    let handle_outputs = Arc::new(O::register(host, table));

    let trap_fn = Arc::new(self);

    move |rt, inputs, wires| {
      let Ok(inputs) = handle_inputs(rt, inputs) else {
        panic!("trap handle inputs - fail");
        return error(rt, wires);
      };

      let handle_outputs = handle_outputs.clone();
      let trap_fn = trap_fn.clone();

      rt.traps.host_fn(move |table, host, task_handler, channels| {
        let outputs = trap_fn(inputs, table, host, task_handler, channels);

        move |rt| {
          handle_outputs(rt, outputs, wires);
        }
      });
    }
  }
}
