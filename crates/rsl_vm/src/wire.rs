//! Copies of values that can move between interpreters.
//!
//! Interpreters never share objects. A snapshot describes a value, everything it can reach,
//! and the global variables that reachable functions use.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use ::bytes::Bytes;
use num_bigint::BigInt;
use rsl_bytecode::{Op, Type};

use crate::datetime::Moment;
use crate::dict::Dict;
use crate::error::{Result, type_error};
use crate::http::{Shared, host_value};
use crate::interp::{Namespace, Vm, bind_method};
use crate::modules::Output;
use crate::value::{
    BuiltinType, Class, DataField, Descriptor, DescriptorKind, Field, Function, Generic, Instance,
    Linked, ModuleKind, Native, Range, Sym, Value,
};

/// Reference inside a snapshot.
#[derive(Clone, Copy, Debug)]
enum Item {
    Undef,
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Native(&'static Native),
    Type(BuiltinType),
    Node(usize),
}

#[derive(Debug)]
enum Node {
    /// Placeholder while the node is being described.
    Pending,
    Big(BigInt),
    Str(String),
    Bytes(Bytes),
    Moment(Moment),
    List(Vec<Item>),
    Tuple(Vec<Item>),
    Dict(Vec<(Item, Item)>),
    Set(Vec<Item>),
    Range(Range),
    Cell(Item),
    Function {
        linked: Arc<Linked>,
        defaults: Vec<Item>,
        cells: Vec<Item>,
        owner: Option<Item>,
    },
    Method(Item, Item),
    Descriptor(DescriptorKind, Item),
    BuiltinClass(&'static str),
    Class {
        name: String,
        bases: Vec<Item>,
        members: Vec<(Sym, Item)>,
        fields: Vec<Sym>,
        declared: Vec<Field>,
        frozen: bool,
        data: Option<Vec<DataField>>,
        namespace: usize,
    },
    Generic(Option<BuiltinType>, Vec<Item>),
    Instance(Item, Vec<Item>),
    NativeModule(String),
    UserModule(String, usize),
    Host(Shared),
}

/// Value that can be sent to another thread.
#[derive(Debug)]
pub struct Snapshot {
    nodes: Vec<Node>,
    roots: Vec<Item>,
    /// The module `logging`, so that its settings apply to every worker.
    logging: Option<Item>,
    /// Global slots used by reachable functions.
    globals: Vec<(usize, Item)>,
    namespaces: Vec<Namespace>,
    global_names: Vec<Sym>,
    search_paths: Vec<std::path::PathBuf>,
}

struct Packer<'a> {
    /// Interpreter state, or `None` when only plain data is allowed.
    vm: Option<&'a Vm>,
    nodes: Vec<Node>,
    known: HashMap<usize, usize>,
    globals: HashMap<usize, Item>,
}

impl Snapshot {
    /// Copies plain data: numbers, strings, and containers of them.
    pub fn plain(values: &[Value]) -> Result<Self> {
        Self::pack(None, values)
    }

    /// Copies values together with the functions, classes, and globals they need.
    pub fn program(vm: &Vm, values: &[Value]) -> Result<Self> {
        Self::pack(Some(vm), values)
    }

    fn pack(vm: Option<&Vm>, values: &[Value]) -> Result<Self> {
        let mut packer = Packer {
            vm,
            nodes: Vec::new(),
            known: HashMap::new(),
            globals: HashMap::new(),
        };
        let roots = packer.items(values)?;
        let logging = vm.and_then(|vm| vm.modules.get("logging"));
        let logging = logging.map(|module| packer.item(module)).transpose()?;
        Ok(Self {
            logging,
            nodes: packer.nodes,
            roots,
            globals: packer.globals.into_iter().collect(),
            namespaces: vm.map_or_else(Vec::new, |vm| vm.namespaces.clone()),
            global_names: vm.map_or_else(Vec::new, |vm| vm.global_names.clone()),
            search_paths: vm.map_or_else(Vec::new, |vm| vm.search_paths.clone()),
        })
    }

    /// Rebuilds plain data.
    pub fn into_values(self) -> Vec<Value> {
        let mut unpacker = Unpacker::new(&self, None);
        self.roots.iter().map(|root| unpacker.item(*root)).collect()
    }

    /// Creates an interpreter that holds copies of the values and their globals.
    pub fn restore(&self, output: Output) -> (Vm, Vec<Value>) {
        let mut vm = Vm::new(output);
        vm.namespaces.clone_from(&self.namespaces);
        vm.global_names.clone_from(&self.global_names);
        vm.globals = vec![Value::Undef; self.global_names.len()];
        vm.search_paths.clone_from(&self.search_paths);
        let mut unpacker = Unpacker::new(self, Some(&mut vm));
        let roots = self.roots.iter().map(|root| unpacker.item(*root)).collect();
        if let Some(module) = self.logging {
            unpacker.item(module);
        }
        let globals: Vec<(usize, Value)> = self
            .globals
            .iter()
            .map(|(slot, item)| (*slot, unpacker.item(*item)))
            .collect();
        for (slot, value) in globals {
            vm.globals[slot] = value;
        }
        (vm, roots)
    }
}

impl Packer<'_> {
    fn items(&mut self, values: &[Value]) -> Result<Vec<Item>> {
        values.iter().map(|value| self.item(value)).collect()
    }

    /// Describes a shared object once.
    fn node(
        &mut self,
        address: usize,
        describe: impl FnOnce(&mut Self) -> Result<Node>,
    ) -> Result<Item> {
        if let Some(index) = self.known.get(&address) {
            return Ok(Item::Node(*index));
        }
        let index = self.nodes.len();
        self.known.insert(address, index);
        self.nodes.push(Node::Pending);
        let node = describe(self)?;
        self.nodes[index] = node;
        Ok(Item::Node(index))
    }

    fn item(&mut self, value: &Value) -> Result<Item> {
        match value {
            Value::Undef => Ok(Item::Undef),
            Value::None => Ok(Item::None),
            Value::Bool(value) => Ok(Item::Bool(*value)),
            Value::Int(value) => Ok(Item::Int(*value)),
            Value::Float(value) => Ok(Item::Float(*value)),
            Value::Big(number) => self.node(Rc::as_ptr(number).addr(), |_| {
                Ok(Node::Big(number.as_ref().clone()))
            }),
            Value::Str(text) => {
                self.node(Rc::as_ptr(text).addr(), |_| Ok(Node::Str(text.to_string())))
            }
            Value::Bytes(bytes) => self.node(Rc::as_ptr(bytes).addr(), |_| {
                Ok(Node::Bytes(Bytes::clone(bytes)))
            }),
            Value::Moment(moment) => self.node(Rc::as_ptr(moment).addr(), |_| {
                Ok(Node::Moment(moment.as_ref().clone()))
            }),
            Value::List(items) => self.node(Rc::as_ptr(items).addr(), |this| {
                this.items(&items.borrow()).map(Node::List)
            }),
            Value::Tuple(items) => self.node(Rc::as_ptr(items).addr(), |this| {
                this.items(items).map(Node::Tuple)
            }),
            Value::Dict(items) => self.node(Rc::as_ptr(items).addr(), |this| {
                let mut pairs = Vec::new();
                for (key, value) in items.borrow().iter() {
                    pairs.push((this.item(key)?, this.item(value)?));
                }
                Ok(Node::Dict(pairs))
            }),
            Value::Set(items) => self.node(Rc::as_ptr(items).addr(), |this| {
                let items = items.borrow();
                let keys: Result<_> = items.iter().map(|(key, _)| this.item(key)).collect();
                keys.map(Node::Set)
            }),
            Value::Range(range) => {
                self.node(Rc::as_ptr(range).addr(), |_| Ok(Node::Range(**range)))
            }
            value if self.vm.is_some() => self.program_item(value),
            value => Err(type_error(format!(
                "cannot send `{}` to another worker",
                value.type_name()
            ))),
        }
    }

    fn program_item(&mut self, value: &Value) -> Result<Item> {
        match value {
            Value::Native(native) => Ok(Item::Native(native)),
            Value::Type(kind) => Ok(Item::Type(*kind)),
            Value::Cell(cell) => self.node(Rc::as_ptr(cell).addr(), |this| {
                this.item(&cell.borrow()).map(Node::Cell)
            }),
            Value::Function(function) => self.node(Rc::as_ptr(function).addr(), |this| {
                this.globals_of(&function.code.linked)?;
                let cells: Vec<Value> = function
                    .cells
                    .iter()
                    .map(|cell| Value::Cell(Rc::clone(cell)))
                    .collect();
                let owner = function
                    .owner
                    .borrow()
                    .as_ref()
                    .and_then(std::rc::Weak::upgrade);
                Ok(Node::Function {
                    linked: Arc::clone(&function.code.linked),
                    defaults: this.items(&function.defaults.borrow())?,
                    cells: this.items(&cells)?,
                    owner: owner
                        .map(|class| this.item(&Value::Class(class)))
                        .transpose()?,
                })
            }),
            Value::Method(method) => self.node(Rc::as_ptr(method).addr(), |this| {
                Ok(Node::Method(
                    this.item(&method.receiver)?,
                    this.item(&method.function)?,
                ))
            }),
            Value::Descriptor(descriptor) => self.node(Rc::as_ptr(descriptor).addr(), |this| {
                Ok(Node::Descriptor(
                    descriptor.kind,
                    this.item(&descriptor.function)?,
                ))
            }),
            Value::Class(class) => self.node(Rc::as_ptr(class).addr(), |this| this.class(class)),
            Value::Generic(generic) => self.node(Rc::as_ptr(generic).addr(), |this| {
                Ok(Node::Generic(generic.base, this.items(&generic.args)?))
            }),
            Value::Instance(instance) => self.node(Rc::as_ptr(instance).addr(), |this| {
                Ok(Node::Instance(
                    this.item(&Value::Class(Rc::clone(&instance.class)))?,
                    this.items(&instance.fields.borrow())?,
                ))
            }),
            Value::Module(module) => self.node(Rc::as_ptr(module).addr(), |this| {
                let ModuleKind::User(namespace) = module.kind else {
                    return Ok(Node::NativeModule(module.name.clone()));
                };
                let slots: Vec<u32> = this.vm.map_or_else(Vec::new, |vm| {
                    vm.namespaces[namespace].slots.values().copied().collect()
                });
                for slot in slots {
                    this.global(slot)?;
                }
                Ok(Node::UserModule(module.name.clone(), namespace))
            }),
            Value::Host(object) => self.node(Rc::as_ptr(object).addr(), |_| {
                object.shared().map(Node::Host).ok_or_else(|| {
                    type_error(format!(
                        "cannot send `{}` to another worker",
                        object.kind().name()
                    ))
                })
            }),
            value => Err(type_error(format!(
                "cannot send `{}` to another worker",
                value.type_name()
            ))),
        }
    }

    fn class(&mut self, class: &Rc<Class>) -> Result<Node> {
        let builtin = self
            .vm
            .and_then(|vm| vm.exceptions.iter().find(|(_, known)| known.id == class.id));
        if let Some((name, _)) = builtin {
            return Ok(Node::BuiltinClass(name));
        }
        let bases: Vec<Value> = class.bases.iter().cloned().map(Value::Class).collect();
        // JSON of a data class may need the classes that its fields name.
        let mut names = Vec::new();
        for field in class.fields.borrow().iter() {
            class_names(&field.ty, &mut names);
        }
        for name in names {
            let namespace = class.namespace.get();
            if let Some(slot) = self.vm.and_then(|vm| vm.class_slot(namespace, &name)) {
                self.global(slot)?;
            }
        }
        // Copied first, because describing a member may look at the class again.
        #[allow(clippy::needless_collect)]
        let members: Vec<(Sym, Value)> = class
            .members
            .borrow()
            .iter()
            .map(|(name, value)| (*name, value.clone()))
            .collect();
        Ok(Node::Class {
            name: class.name.clone(),
            bases: self.items(&bases)?,
            members: members
                .into_iter()
                .map(|(name, value)| Ok((name, self.item(&value)?)))
                .collect::<Result<_>>()?,
            fields: class.layout.borrow().names.clone(),
            declared: class.fields.borrow().clone(),
            frozen: class.frozen.get(),
            data: class.data.borrow().as_ref().map(|data| data.to_vec()),
            namespace: class.namespace.get(),
        })
    }

    /// Describes the globals that code and its nested functions use.
    fn globals_of(&mut self, linked: &Arc<Linked>) -> Result<()> {
        for op in &linked.ops {
            if let Op::LoadGlobal(_, slot) | Op::StoreGlobal(_, slot) = op {
                self.global(*slot)?;
            }
        }
        for function in &linked.functions {
            self.globals_of(function)?;
        }
        Ok(())
    }

    fn global(&mut self, slot: u32) -> Result<()> {
        let slot = slot as usize;
        if self.globals.contains_key(&slot) {
            return Ok(());
        }
        let value = self
            .vm
            .and_then(|vm| vm.globals.get(slot).cloned())
            .unwrap_or_default();
        self.globals.insert(slot, Item::Undef);
        let item = self.item(&value)?;
        self.globals.insert(slot, item);
        Ok(())
    }
}

/// Collects the classes that a type mentions.
fn class_names(ty: &Type, out: &mut Vec<String>) {
    match ty {
        Type::Class(name) => out.push(name.clone()),
        Type::ListOf(item) | Type::SetOf(item) | Type::TupleAll(item) => class_names(item, out),
        Type::DictOf(pair) => {
            class_names(&pair.0, out);
            class_names(&pair.1, out);
        }
        Type::TupleOf(types) | Type::Union(types) => {
            for ty in types {
                class_names(ty, out);
            }
        }
        _ => {}
    }
}

struct Unpacker<'a> {
    snapshot: &'a Snapshot,
    vm: Option<&'a mut Vm>,
    built: Vec<Value>,
}

impl<'a> Unpacker<'a> {
    fn new(snapshot: &'a Snapshot, vm: Option<&'a mut Vm>) -> Self {
        Self {
            snapshot,
            vm,
            built: vec![Value::Undef; snapshot.nodes.len()],
        }
    }

    fn items(&mut self, items: &[Item]) -> Vec<Value> {
        items.iter().map(|item| self.item(*item)).collect()
    }

    fn item(&mut self, item: Item) -> Value {
        match item {
            Item::Undef => Value::Undef,
            Item::None => Value::None,
            Item::Bool(value) => Value::Bool(value),
            Item::Int(value) => Value::Int(value),
            Item::Float(value) => Value::Float(value),
            Item::Native(native) => Value::Native(native),
            Item::Type(kind) => Value::Type(kind),
            Item::Node(index) => {
                if matches!(self.built[index], Value::Undef) {
                    self.build(index);
                }
                self.built[index].clone()
            }
        }
    }

    /// Builds a node. Containers are registered before their contents, so cycles work.
    fn build(&mut self, index: usize) {
        let snapshot = self.snapshot;
        let value = match &snapshot.nodes[index] {
            Node::Pending => Value::None,
            Node::Big(number) => Value::big(number.clone()),
            Node::Str(text) => Value::str(text.as_str()),
            Node::Bytes(bytes) => Value::Bytes(Rc::new(bytes.clone())),
            Node::Moment(moment) => Value::Moment(Rc::new(moment.clone())),
            Node::Range(range) => Value::Range(Rc::new(*range)),
            Node::Tuple(items) => Value::tuple(self.items(items)),
            Node::List(items) => {
                let list = Rc::new(RefCell::new(Vec::new()));
                self.built[index] = Value::List(Rc::clone(&list));
                let items = self.items(items);
                *list.borrow_mut() = items;
                return;
            }
            Node::Dict(pairs) => {
                let dict = Rc::new(RefCell::new(Dict::default()));
                self.built[index] = Value::Dict(Rc::clone(&dict));
                for (key, value) in pairs {
                    let (key, value) = (self.item(*key), self.item(*value));
                    // The key was hashable in the original dict.
                    let _ = dict.borrow_mut().insert(key, value);
                }
                return;
            }
            Node::Set(items) => {
                let mut set = Dict::default();
                for key in self.items(items) {
                    let _ = set.insert(key, Value::None);
                }
                Value::set(set)
            }
            Node::Cell(item) => {
                let cell = Rc::new(RefCell::new(Value::Undef));
                self.built[index] = Value::Cell(Rc::clone(&cell));
                let value = self.item(*item);
                *cell.borrow_mut() = value;
                return;
            }
            Node::Function {
                linked,
                defaults,
                cells,
                owner,
            } => return self.function(index, linked, defaults, cells, *owner),
            Node::Generic(base, args) => Value::Generic(Rc::new(Generic {
                base: *base,
                args: self.items(args),
            })),
            Node::Method(receiver, function) => {
                let receiver = self.item(*receiver);
                bind_method(receiver, self.item(*function))
            }
            Node::Descriptor(kind, function) => Value::Descriptor(Rc::new(Descriptor {
                kind: *kind,
                function: self.item(*function),
            })),
            Node::BuiltinClass(name) => self
                .vm
                .as_ref()
                .and_then(|vm| vm.exceptions.get(name).cloned())
                .map_or(Value::None, Value::Class),
            Node::Class {
                name,
                bases,
                members,
                fields,
                declared,
                frozen,
                data,
                namespace,
            } => {
                if let Some(class) = self.class(index, name, bases, declared) {
                    for field in fields {
                        class.slot(*field);
                    }
                    for (name, member) in members {
                        let member = self.item(*member);
                        if let Some(vm) = &mut self.vm {
                            vm.set_member(&class, *name, member);
                        }
                    }
                    class.frozen.set(*frozen);
                    *class.data.borrow_mut() = data.clone().map(Rc::new);
                    class.namespace.set(*namespace);
                }
                return;
            }
            Node::Instance(class, fields) => {
                let Value::Class(class) = self.item(*class) else {
                    return;
                };
                let instance = Rc::new(Instance::new(class));
                self.built[index] = Value::Instance(Rc::clone(&instance));
                let fields = self.items(fields);
                *instance.fields.borrow_mut() = fields;
                return;
            }
            Node::NativeModule(name) => self
                .vm
                .as_mut()
                .and_then(|vm| vm.import(name).ok())
                .unwrap_or(Value::None),
            Node::UserModule(name, namespace) => {
                let module = Vm::user_module(name, *namespace);
                if let Some(vm) = &mut self.vm {
                    vm.modules.insert(name.clone(), module.clone());
                }
                module
            }
            Node::Host(shared) => host_value(shared.clone()),
        };
        self.built[index] = value;
    }

    fn function(
        &mut self,
        index: usize,
        linked: &Arc<Linked>,
        defaults: &[Item],
        cells: &[Item],
        owner: Option<Item>,
    ) {
        let cells = self
            .items(cells)
            .into_iter()
            .filter_map(|cell| match cell {
                Value::Cell(cell) => Some(cell),
                _ => None,
            })
            .collect();
        if !matches!(self.built[index], Value::Undef) {
            // A captured variable refers back to this function and built it already.
            return;
        }
        let Some(vm) = &mut self.vm else {
            return;
        };
        let function = Rc::new(Function {
            code: vm.code(linked),
            defaults: RefCell::new(Vec::new()),
            cells,
            owner: RefCell::new(None),
        });
        self.built[index] = Value::Function(Rc::clone(&function));
        let defaults = self.items(defaults);
        *function.defaults.borrow_mut() = defaults;
        if let Some(owner) = owner
            && let Value::Class(class) = self.item(owner)
        {
            *function.owner.borrow_mut() = Some(Rc::downgrade(&class));
        }
    }

    fn class(
        &mut self,
        index: usize,
        name: &str,
        bases: &[Item],
        declared: &[Field],
    ) -> Option<Rc<Class>> {
        let bases = self.items(bases);
        let class = self.vm.as_mut()?.make_class(name, &bases).ok()?;
        for field in declared {
            class.declare(field.clone());
        }
        self.built[index] = Value::Class(Rc::clone(&class));
        Some(class)
    }
}
