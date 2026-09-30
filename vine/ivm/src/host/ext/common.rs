use std::{
  eprintln,
  fs::{File, OpenOptions},
  io::{self, ErrorKind, Read, Write},
  marker::PhantomData,
  mem::transmute,
  println,
};

use ivy::{name::Table, text::parser::Parser};
use vine_util::register::Register;

use crate::{
  handle::{GraftHandle, ProgramHandle},
  host::{
    Host,
    ext::{
      ExtFn, ExtInput, ExtInputs, ExtOutput, ExtOutputs, ExtTyBoxed, ExtTyRegister, FromRegister,
      Invalid, Live, error,
    },
  },
  program::Program,
  runtime::{
    ParseResult, ResolveResult, Runtime,
    addr::Addr,
    ext::{Boxed, ExtTyCast, ExtTyCastStatic, ExtVal},
    graft::Graft,
    port::{Port, Tag},
    task::TaskToken,
    wire::Wire,
    word::Word,
  },
};

pub fn all<'ivm, R: Read, W: Write>(
  args: &'ivm [String],
  stdin: impl Copy + Fn() -> R + Send + Sync + 'ivm,
  stdout: impl Copy + Fn() -> W + Send + Sync + 'ivm,
) -> impl Register<Host<'ivm>> {
  (
    twine(),
    fundamental(),
    arithmetic(),
    io_meta(),
    io_stdio_with(stdin, stdout),
    io_args(args),
    io_error(),
    io_file(),
  )
}

pub(crate) struct TaskPollOutput<'ivm> {
  task: TaskToken,
  output_wire: Wire<'ivm>,
  encoder: Box<
    dyn Fn(&mut Runtime<'ivm, '_>, Result<ExtVal<'ivm>, TaskToken>) -> ExtVal<'ivm>
      + Send
      + Sync
      + 'ivm,
  >,
}

impl<'ivm> TaskPollOutput<'ivm> {
  pub fn write_output(self, rt: &mut Runtime<'ivm, '_>, output: Option<ExtVal<'ivm>>) {
    match &output {
      Some(_) => println!("POLL: DONE"),
      None => println!("POLL: NOT_DONE | Returning {:?}", self.task),
    }

    let output = output.ok_or(self.task);

    println!(
      "POLL | Finished polling task {:?}, returned to task {:?}",
      self.task.id, rt.current_task
    );

    println!("POLL | Writing value {:?}", output);

    let val = (self.encoder)(rt, output);

    println!("POLL | Writing ExtVal {:?}", val);

    let p = Port::new_ext_val(val);

    println!("POLL | Connecting {:?} to {:?}", self.output_wire, p);

    rt.link_wire(self.output_wire, p);
  }
}

/// NOTE: RENAME! (Or split up into appropriately named groups)
pub fn twine<'ivm>() -> impl Register<Host<'ivm>> {
  (
    ExtFn("ivm:ivy:parse", |host: &mut Host<'ivm>, table: &mut Table| {
      let output_encoder =
        <ParseResult<'ivm> as ExtOutput<'ivm, Result<FromRegister, ()>>>::register(host, table);

      move |rt: &mut Runtime<'ivm, '_>, source: String, [output]: [Wire<'ivm>; 1]| {
        // This clones the output encoder for every call of the ExtFn, so I might
        // register it somewhere else instead (I just have to figure out some
        // lifetime stuff I think)
        let output_encoder = Box::new(output_encoder.clone());

        rt.traps.host_fn(move |table, host, _| {
          let program = {
            Parser::parse(table, &source)
              .and_then(|nets| nets.to_flat_nets())
              .map(|nets| {
                let program = Program::new(host, table, &nets);
                let handle = ProgramHandle::new(host.ivm.programs.push(Box::new(program)));

                handle
              })
              .map_err(|diag| diag.to_string())
          };

          move |rt| {
            let output_val = (output_encoder)(rt, program);
            rt.link_wire(output, Port::new_ext_val(output_val));
          }
        });
      }
    }),
    ExtFn("ivm:program:resolve", move |host: &mut Host<'ivm>, table: &mut Table| {
      host.register_ext_ty::<ProgramHandle>();

      let output_encoder =
        <ResolveResult<'ivm> as ExtOutput<'ivm, Result<FromRegister, ()>>>::register(host, table);

      move |rt: &mut Runtime<'ivm, '_>,
            (program, entry): (ProgramHandle<'ivm>, String),
            [output]: [Wire<'ivm>; 1]| {
        eprintln!("Resolving graft");

        // This clones the output encoder for every call of the ExtFn, so I might
        // register it somewhere else instead (I just have to figure out some
        // lifetime stuff I think)
        let output_encoder = Box::new(output_encoder.clone());

        rt.traps.host_fn(move |table, _host, _| {
          let name = table.add_path_name(&entry);
          let graft = program.graft(name).ok_or_else(|| format!("missing Ivy entry '{}'", entry));

          move |rt| {
            let output_val = (output_encoder)(rt, graft);
            rt.link_wire(output, Port::new_ext_val(output_val));
          }
        });
      }
    }),
    ExtFn("ivm:graft:invoke", move |host: &mut Host<'ivm>, _table: &mut Table| {
      host.register_ext_ty::<GraftHandle>();

      move |rt: &mut Runtime<'ivm, '_>,
            graft: GraftHandle<'ivm>,
            [input, output]: [Wire<'ivm>; 2]| {
        eprintln!("Grafting graft");

        let boundary = unsafe { rt.new_node(Tag::Comb, 0) };

        rt.link_wire_wire(boundary.1, input);
        rt.link_wire_wire(boundary.2, output);

        rt.link(Port::new_graft(graft.graft()), boundary.0);
      }
    }),
    ExtFn("ivm:ext:inspect", move |value: ExtVal| {
      let ty_id = value.ty_id();
      println!("{:?}", ty_id);
    }),
    ExtFn("debug:print", move |_rt: &mut Runtime<'ivm, '_>, string: String| {
      println!("{}", string);
    }),
    ExtFn(
      "ivm:wire:inspect",
      move |rt: &mut Runtime<'ivm, '_>, _val: ExtVal<'ivm>, [wire]: [Wire<'ivm>; 1]| {
        println!(
          "INSPECTING WIRE: {:?}\n\tTarget: {:?}\n\tFollow: {:?}",
          wire.addr(),
          wire.load_target().map(|port| port),
          rt.follow_ref(&Port::new_wire(wire)),
        );
      },
    ),
    ExtFn("ivm:task:spawn", |host: &mut Host<'ivm>, table: &mut Table| {
      let output_encoder = <TaskToken as ExtOutput<'ivm, FromRegister>>::register(host, table);

      move |rt: &mut Runtime<'ivm, '_>,
            (graft, input): (GraftHandle<'ivm>, ExtVal<'ivm>),
            [spawn_output]: [Wire<'ivm>; 1]| {
        // This clones the output encoder for every call of the ExtFn, so I might
        // register it somewhere else instead (I just have to figure out some
        // lifetime stuff I think)
        let output_encoder = Box::new(output_encoder.clone());

        let boundary = unsafe { rt.new_node(Tag::Comb, 0) };

        rt.traps.host_fn(move |_, _, task_handler| {
          let new_task = task_handler.new_task(boundary.2);
          println!("spawn, we got task id {:?}", new_task);
          move |rt| {
            rt.in_task(new_task, |rt| {
              rt.link_wire(boundary.1, Port::new_ext_val(input));
              rt.link(boundary.0, Port::new_graft(graft.graft()));
            });

            let task_token = TaskToken { id: new_task };
            let output_val = output_encoder(rt, task_token);
            rt.link_wire(spawn_output, Port::new_ext_val(output_val));
          }
        });
      }
    }),
    ExtFn("ivm:task:poll", |host: &mut Host<'ivm>, table: &mut Table| {
      let output_encoder = <Result<ExtVal<'ivm>, TaskToken> as ExtOutput<
        'ivm,
        Result<(), FromRegister>,
      >>::register(host, table);

      let int_encoder = <i32 as ExtOutput<'ivm, ()>>::register(host, table);

      move |rt: &mut Runtime<'ivm, '_>,
            (task, budget): (TaskToken, u32),
            [output]: [Wire<'ivm>; 1]| {
        // This clones the output encoder for every call of the ExtFn, so I might
        // register it somewhere else instead (I just have to figure out some
        // lifetime stuff I think)
        let output_encoder = Box::new(output_encoder.clone());
        let int_encoder = Box::new(int_encoder.clone());

        println!("poll, we're polling task id {:?} with budget {}", task, budget);

        let tpo = TaskPollOutput { task, output_wire: output, encoder: output_encoder };

        //let i = (int_encoder)(rt, 67000);
        //tpo.write_output(rt, Some(i));

        debug_assert!(rt.next_task.is_none());
        rt.next_task = Some((task.id, budget as usize, Some(tpo)));

        /*let int = (int_encoder)(rt, 67);
        let val = (output_encoder)(rt, Ok(int));

        println!("POLL | Writing {:?}", val);

        let p = Port::new_ext_val(val);

        println!("POLL | Connecting {:?} to {:?}", output, p);

        rt.link_wire(output, p);*/
      }
    }),
  )
}

pub fn fundamental<'ivm>() -> impl Register<Host<'ivm>> {
  (
    ExtFn("ivm:pair", |(a, b): (ExtVal<'ivm>, ExtVal<'ivm>)| Pair(a, b)),
    ExtFn("ivm:unpair", |Pair(a, b)| (a, b)),
    ExtFn("ivm:ref", |host: &mut Host<'ivm>, _: &mut Table| {
      let ref_ = host.register_ext_ty::<Ref>();
      move |rt: &mut Runtime<'ivm, '_>, [a]: [ExtVal<'ivm>; 1], [b, wire]: [Wire<'ivm>; 2]| {
        let value = ref_.wrap(rt, Ref(a, b));
        rt.link_wire(wire, Port::new_ext_val(value));
      }
    }),
    ExtFn(
      "ivm:branch",
      |rt: &mut Runtime<'ivm, '_>,
       (index, branches): (u32, Branches<'ivm>),
       [wire]: [Wire<'ivm>; 1]| {
        let Some(branch) = branches.0.get(index as usize) else { return error(rt, [wire]) };
        let graft = Port::new_graft(unsafe { &**branch });
        rt.link_wire(wire, graft);
      },
    ),
    ExtFn("ivm:list:new", |Nil| Boxed::new(ExtList(Vec::new()))),
    ExtFn("ivm:list:len", |list: Boxed<ExtList<'ivm>>| (list.0.len() as u32, list)),
    ExtFn("ivm:list:push", |(mut list, value): (Boxed<ExtList<'ivm>>, ExtVal<'ivm>)| {
      list.0.push(value);
      list
    }),
    ExtFn("ivm:list:pop", |mut list: Boxed<ExtList<'ivm>>| {
      Ok((list.0.pop().ok_or(Invalid)?, list))
    }),
    ExtFn(
      "ivm:list:drop",
      |list: Boxed<ExtList<'ivm>>| {
        if list.0.is_empty() { Ok(()) } else { Err(Invalid) }
      },
    ),
  )
}

pub fn arithmetic<'ivm>() -> impl Register<Host<'ivm>> {
  use vine_util::arithmetic::{Define, arithmetic};

  struct Arithmetic<T>(PhantomData<T>);

  impl<
    'ivm,
    I: ExtInputs<'ivm, IN, IW>,
    const IN: usize,
    IW,
    O: ExtOutputs<'ivm, ON, OW>,
    const ON: usize,
    OW,
  > Define<I, O, Arithmetic<([IW; IN], [OW; ON])>> for Host<'ivm>
  {
    fn define(
      (host, table): (&mut Host<'ivm>, &mut Table),
      name: &'static str,
      f: impl 'static + Send + Sync + Fn(I) -> O,
    ) {
      host.register_ext_fn(table, name, f);
    }
  }

  arithmetic(Invalid)
}

pub fn io_meta<'ivm>() -> impl Register<Host<'ivm>> {
  (
    ExtFn("vi:io:split", |IO| (IO, IO)),
    ExtFn("vi:io:merge", |(IO, IO)| IO),
    ExtFn("vi:io:ready", |IO| (true, IO)),
  )
}

pub fn io_stdio<'ivm>() -> impl Register<Host<'ivm>> {
  io_stdio_with(io::stdin, io::stdout)
}

pub fn io_stdio_with<'ivm, R: Read, W: Write>(
  stdin: impl Copy + Fn() -> R + Send + Sync + 'ivm,
  stdout: impl Copy + Fn() -> W + Send + Sync + 'ivm,
) -> impl Register<Host<'ivm>> {
  (
    ExtFn("root:io:print_char", move |(IO, n): (IO, u32)| -> IO {
      write!(stdout(), "{}", char::try_from(n).unwrap()).unwrap();
      IO
    }),
    ExtFn("root:io:print_byte", move |(IO, b): (IO, u32)| -> IO {
      stdout().write_all(&[b as u8]).unwrap();
      IO
    }),
    ExtFn("root:io:flush", move |IO| -> IO {
      stdout().flush().unwrap();
      IO
    }),
    ExtFn("root:io:read_byte", move |IO| -> (u32, IO) {
      let mut buf = [0];
      let count = stdin().read(&mut buf).unwrap();
      let byte = if count == 0 { u32::MAX } else { buf[0] as u32 };
      (byte, IO)
    }),
    ExtFn("root:io:read_char", move |IO| -> Result<(u32, IO), Invalid> {
      Ok(match read_char(stdin()).map_err(|_| Invalid)? {
        (0, None) => (u32::MAX, IO),
        (_, None) => (char::REPLACEMENT_CHARACTER as u32, IO),
        (_, Some(c)) => (c as u32, IO),
      })
    }),
  )
}

pub fn io_args<'ivm>(args: &'ivm [String]) -> impl Register<Host<'ivm>> {
  ExtFn("root:io:args", |IO| (List(args.iter().map(|str| List(str.chars()))), IO))
}

pub fn io_file<'ivm>() -> impl Register<Host<'ivm>> {
  (
    ExtFn("root:io:file:open", |(_, path): (IO, String)| {
      (OpenOptions::new().read(true).append(true).open(path), IO)
    }),
    ExtFn("root:io:file:create", |(_, path): (IO, String)| {
      (OpenOptions::new().create(true).write(true).truncate(true).open(path), IO)
    }),
    ExtFn("root:io:file:close", |_: (IO, File)| IO),
    ExtFn("root:io:file:read_byte", |(_, mut file): (IO, Boxed<File>)| {
      let mut buf = [0u8];
      (file.read(&mut buf).map(|read| if read == 0 { u32::MAX } else { buf[0] as u32 }), IO, file)
    }),
    ExtFn("root:io:file:read_char", |(_, file): (IO, Boxed<File>)| {
      let result = match read_char(&*file) {
        Ok((_, Some(char))) => Ok(char as u32),
        Ok((0, None)) => Ok(u32::MAX),
        Ok(_) => Ok(char::REPLACEMENT_CHARACTER as u32),
        Err(e) => Err(e),
      };
      (result, IO, file)
    }),
    ExtFn("root:io:file:write_byte", |(_, mut file, byte): (IO, Boxed<File>, u32)| {
      (file.write_all(&[byte as u8]).map(|_| Nil), IO, file)
    }),
    ExtFn("root:io:file:write_char", |(_, mut file, char): (IO, Boxed<File>, char)| {
      (write!(file, "{char}").map(|_| Nil), IO, file)
    }),
  )
}

pub fn io_error<'ivm>() -> impl Register<Host<'ivm>> {
  (
    ExtFn("root:io:error:code", |error: Boxed<io::Error>| {
      let code = match error.kind() {
        ErrorKind::NotFound => 1,
        ErrorKind::PermissionDenied => 2,
        ErrorKind::AlreadyExists => 3,
        ErrorKind::NotADirectory => 4,
        ErrorKind::IsADirectory => 5,
        ErrorKind::ReadOnlyFilesystem => 6,
        _ => 0,
      };
      (code, error)
    }),
    ExtFn("root:io:error:message", |error: Boxed<io::Error>| {
      let message = format!("{:?}", &*error);
      (message, error)
    }),
    ExtFn("root:io:error:drop", |_: io::Error| {}),
  )
}

pub struct IO;

impl<'ivm> ExtTyRegister<'ivm> for IO {
  type With<'x> = IO;
}

impl<'ivm> ExtTyCastStatic<'ivm> for IO {
  const COPY: bool = false;

  fn into_payload_static(_: IO) -> Word {
    Word::from_bits(0)
  }

  unsafe fn from_payload_static(_: Word) -> Self {
    IO
  }
}

pub struct Nil;

impl<'ivm> ExtTyRegister<'ivm> for Nil {
  type With<'x> = Nil;
}

impl<'ivm> ExtTyCastStatic<'ivm> for Nil {
  const COPY: bool = true;

  #[inline(always)]
  fn into_payload_static(_: Nil) -> Word {
    Word::from_bits(0)
  }

  #[inline(always)]
  unsafe fn from_payload_static(_: Word) -> Nil {
    Nil
  }
}

pub struct Pair<'ivm>(pub ExtVal<'ivm>, pub ExtVal<'ivm>);

impl<'ivm> ExtTyRegister<'ivm> for Pair<'ivm> {
  type With<'x> = Pair<'x>;
}

impl<'ivm> ExtTyCast<'ivm> for Pair<'ivm> {
  const COPY: bool = false;

  fn into_payload(rt: &mut Runtime<'ivm, '_>, Pair(a, b): Self) -> Word {
    Word::from_ptr(rt.make_pair(a.bits(), b.bits()).0)
  }

  unsafe fn from_payload(rt: &mut Runtime<'ivm, '_>, payload: Word) -> Self {
    unsafe {
      let (a, b) = rt.take_pair(Addr(payload.ptr()));
      Pair(ExtVal::from_bits(a), ExtVal::from_bits(b))
    }
  }
}

pub struct Ref<'ivm>(pub ExtVal<'ivm>, pub Wire<'ivm>);

impl<'ivm> ExtTyRegister<'ivm> for Ref<'ivm> {
  type With<'x> = Ref<'x>;
}

impl<'ivm> ExtTyCast<'ivm> for Ref<'ivm> {
  const COPY: bool = false;

  fn into_payload(rt: &mut Runtime<'ivm, '_>, Ref(a, b): Self) -> Word {
    Word::from_ptr(rt.make_pair(a.bits(), Word::from_ptr(b.addr().0)).0)
  }

  unsafe fn from_payload(rt: &mut Runtime<'ivm, '_>, payload: Word) -> Self {
    unsafe {
      let (a, b) = rt.take_pair(Addr(payload.ptr()));
      Ref(ExtVal::from_bits(a), Wire::from_addr(Addr(b.ptr())))
    }
  }
}

impl<'ivm> ExtTyRegister<'ivm> for u32 {
  type With<'x> = Self;
}

impl<'ivm> ExtTyCastStatic<'ivm> for u32 {
  const COPY: bool = true;

  #[inline(always)]
  fn into_payload_static(value: u32) -> Word {
    Word::from_bits((value as u64) << 3)
  }

  #[inline(always)]
  unsafe fn from_payload_static(payload: Word) -> u32 {
    (payload.bits() >> 3) as u32
  }
}

impl<'ivm> ExtTyCast<'ivm> for u64 {
  const COPY: bool = false;

  #[inline(always)]
  fn into_payload(rt: &mut Runtime<'ivm, '_>, value: u64) -> Word {
    Word::from_ptr(rt.make_pair(Word::from_bits(value), Word::from_bits(0)).0)
  }

  #[inline(always)]
  unsafe fn from_payload(rt: &mut Runtime<'ivm, '_>, payload: Word) -> u64 {
    let (value, _) = unsafe { rt.take_pair(Addr(payload.ptr())) };
    value.bits()
  }
}

impl<'ivm> ExtTyRegister<'ivm> for f32 {
  type With<'x> = Self;
}

impl<'ivm> ExtTyCastStatic<'ivm> for f32 {
  const COPY: bool = true;

  #[inline(always)]
  fn into_payload_static(value: f32) -> Word {
    u32::into_payload_static(value.to_bits())
  }

  #[inline(always)]
  unsafe fn from_payload_static(payload: Word) -> f32 {
    f32::from_bits(unsafe { u32::from_payload_static(payload) })
  }
}

impl<'ivm> ExtTyRegister<'ivm> for f64 {
  type With<'x> = Self;
}

impl<'ivm> ExtTyCast<'ivm> for f64 {
  const COPY: bool = false;

  #[inline(always)]
  fn into_payload(rt: &mut Runtime<'ivm, '_>, value: f64) -> Word {
    u64::into_payload(rt, value.to_bits())
  }

  #[inline(always)]
  unsafe fn from_payload(rt: &mut Runtime<'ivm, '_>, payload: Word) -> f64 {
    f64::from_bits(unsafe { u64::from_payload(rt, payload) })
  }
}

impl<'ivm> ExtOutput<'ivm, ()> for bool {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Clone + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm> {
    let u32 = <u32 as ExtOutput<_>>::register(host, table);
    move |rt, value| u32(rt, value as u32)
  }
}

impl<'ivm> ExtInput<'ivm, ()> for i32 {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Fn(&mut Runtime<'ivm, '_>, ExtVal<'ivm>) -> Result<Self, Invalid>
  {
    let u32 = <u32 as ExtInput<_>>::register(host, table);
    move |rt, value| Ok(u32(rt, value)? as i32)
  }
}

impl<'ivm> ExtOutput<'ivm, ()> for i32 {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Clone + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm> {
    let u32 = <u32 as ExtOutput<_>>::register(host, table);
    move |rt, value| u32(rt, value as u32)
  }
}

impl<'ivm> ExtInput<'ivm, ()> for char {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Fn(&mut Runtime<'ivm, '_>, ExtVal<'ivm>) -> Result<Self, Invalid>
  {
    let u32 = <u32 as ExtInput<_>>::register(host, table);
    move |rt, value| char::from_u32(u32(rt, value)?).ok_or(Invalid)
  }
}

impl<'ivm> ExtOutput<'ivm, ()> for char {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Clone + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm> {
    let u32 = <u32 as ExtOutput<_>>::register(host, table);
    move |rt, value| u32(rt, value as u32)
  }
}

// We need to use a borrowed box here since a `&[T]` would be a fat pointer
// (ptr + size) which wouldn't fit into a 64-bit `Word`.
#[allow(clippy::borrowed_box)]
pub struct Branches<'ivm>(pub &'ivm Box<[*const Graft<'ivm>]>);

impl<'ivm> ExtTyRegister<'ivm> for Branches<'ivm> {
  type With<'x> = Branches<'x>;
}

impl<'ivm> ExtTyCastStatic<'ivm> for Branches<'ivm> {
  const COPY: bool = true;

  fn into_payload_static(branch: Branches<'ivm>) -> Word {
    Word::from_ptr(branch.0 as *const _ as *const ())
  }

  unsafe fn from_payload_static(payload: Word) -> Self {
    Branches(unsafe { &*(payload.ptr() as *const _) })
  }
}

pub struct ExtList<'ivm>(Vec<ExtVal<'ivm>>);

impl<'ivm> ExtTyBoxed<'ivm> for ExtList<'ivm> {
  type With<'x> = ExtList<'x>;
}

pub struct List<I>(I);
impl<'ivm, T: ExtOutput<'ivm, W>, W, I: IntoIterator<Item = T>> ExtOutput<'ivm, List<W>>
  for List<I>
{
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm, T, I, W> + Live<'ivm> + Clone + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm>
  {
    let convert_entry = T::register(host, table);
    let list = host.register_ext_ty::<Boxed<ExtList>>();
    move |rt, List(iter)| {
      let vec = Vec::from_iter(iter.into_iter().map(|value| convert_entry(rt, value)));
      list.wrap(rt, Boxed::new(ExtList(vec)))
    }
  }
}

pub fn from_list<'ivm, T: ExtInput<'ivm, W>, W, C: FromIterator<T>>(
  host: &mut Host<'ivm>,
  table: &mut Table,
) -> impl use<'ivm, T, C, W> + Live<'ivm> + Fn(&mut Runtime<'ivm, '_>, ExtVal<'ivm>) -> Result<C, Invalid>
{
  let input_entry = T::register(host, table);
  let list = host.register_ext_ty::<Boxed<ExtList<'ivm>>>();
  move |rt, value| {
    let vec = list.unwrap(rt, value).ok_or(Invalid)?.into_inner().0;
    vec.into_iter().map(|entry| input_entry(rt, entry)).collect()
  }
}

impl<'ivm, T: ExtInput<'ivm, W>, W> ExtInput<'ivm, Vec<W>> for Vec<T> {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm, T, W>
  + Live<'ivm>
  + Fn(&mut Runtime<'ivm, '_>, ExtVal<'ivm>) -> Result<Self, Invalid> {
    from_list(host, table)
  }
}

impl<'ivm, T: ExtOutput<'ivm, W>, W> ExtOutput<'ivm, Vec<W>> for Vec<T> {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm, T, W> + Live<'ivm> + Clone + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm>
  {
    let handle = <List<_> as ExtOutput<_>>::register(host, table);
    move |rt, vec| handle(rt, List(vec))
  }
}

impl<'ivm> ExtInput<'ivm, ()> for String {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Fn(&mut Runtime<'ivm, '_>, ExtVal<'ivm>) -> Result<Self, Invalid>
  {
    from_list::<char, _, String>(host, table)
  }
}

impl<'ivm> ExtOutput<'ivm, ()> for String {
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm> + Live<'ivm> + Clone + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm> {
    let handle = <List<_> as ExtOutput<_>>::register(host, table);
    // SAFETY: `handle` drains the `Chars` iterator synchronously before returning,
    // and `str` is owned by this call, so the borrow never actually escapes past
    // the local stack frame despite its forged `'ivm` lifetime.
    move |rt, str| unsafe { handle(rt, List(extend_lifetime(&str).chars())) }
  }
}

impl<'ivm, T: ExtOutput<'ivm, TW>, TW, E: ExtOutput<'ivm, EW>, EW> ExtOutput<'ivm, Result<TW, EW>>
  for Result<T, E>
{
  fn register(
    host: &mut Host<'ivm>,
    table: &mut Table,
  ) -> impl use<'ivm, T, E, TW, EW>
  + Live<'ivm>
  + 'ivm
  + Clone
  + Fn(&mut Runtime<'ivm, '_>, Self) -> ExtVal<'ivm> {
    let handle_t = T::register(host, table);
    let handle_e = E::register(host, table);
    let n32 = host.register_ext_ty::<u32>();
    let pair = host.register_ext_ty::<Pair>();
    move |rt, result| {
      let (tag, value) = match result {
        Err(err) => (n32.wrap_static(0), handle_e(rt, err)),
        Ok(value) => (n32.wrap_static(1), handle_t(rt, value)),
      };
      pair.wrap(rt, Pair(tag, value))
    }
  }
}

impl<'ivm> ExtTyBoxed<'ivm> for File {
  type With<'x> = File;
}

impl<'ivm> ExtTyBoxed<'ivm> for io::Error {
  type With<'x> = io::Error;
}

/// Attempts to read a single unicode character from `reader`, returning the
/// number of bytes read and whether the unicode character they correspond to.
/// If the read bytes are not a valid UTF-8 character, `(num_bytes, None)` is
/// returned.
fn read_char<R: Read>(mut reader: R) -> Result<(usize, Option<char>), io::Error> {
  let mut buf = [0];
  let count = reader.read(&mut buf)?;

  match (count, buf[0].leading_ones()) {
    (0, _) => Ok((0, None)),
    (_, 0) => Ok((1, Some(buf[0] as char))),
    (_, 2) => read_bytes_into_char(reader, buf[0], 1),
    (_, 3) => read_bytes_into_char(reader, buf[0], 2),
    (_, 4) => read_bytes_into_char(reader, buf[0], 3),
    _ => Ok((1, None)),
  }
}

/// Attempts to read `n` bytes from `reader`, and returns the actual number of
/// bytes read, and the `char` composed of the `first_byte` and the 1-3 newly
/// read bytes.
///
/// If less than `n` bytes are read, or if the bytes are invalid UTF-8,
/// `(num_bytes, None)` is returned.
fn read_bytes_into_char<R: Read>(
  mut reader: R,
  first_byte: u8,
  n: usize,
) -> Result<(usize, Option<char>), io::Error> {
  assert!((1..=3).contains(&n));

  let buf = &mut [0; 4][..(n + 1)];
  let count = reader.read(&mut buf[1..])?;
  if count != n {
    return Ok((count, None));
  }

  buf[0] = first_byte;

  Ok((n, str::from_utf8(buf).ok().and_then(|s| s.chars().next())))
}

unsafe fn extend_lifetime<'a, T>(x: &T) -> &'a T {
  unsafe { transmute(x) }
}
