//! Runtime values. A `Value` is sixteen bytes; larger data lives behind `Rc`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::rc::{Rc, Weak};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use arrayvec::ArrayString;
use num_bigint::BigInt;
use rsl_bytecode::{Chunk, Moment as Kind, Op, ParamKind, Type};

use crate::datetime::Moment;
use crate::interp::matches_type;

use crate::dict::Dict;
use crate::error::{Origin, Result};
use crate::http::HostObject;
use crate::interp::Vm;
use crate::unboxed::Plan;

/// Runtime value.
#[derive(Clone, Debug, Default)]
pub enum Value {
    /// Unset variable. It never becomes visible to a program.
    #[default]
    Undef,
    /// None.
    None,
    /// Boolean.
    Bool(bool),
    /// Integer that fits 64 bits.
    Int(i64),
    /// Float.
    Float(f64),
    /// Integer outside the 64-bit range.
    Big(Rc<BigInt>),
    /// String.
    Str(Rc<Str>),
    /// Bytes.
    Bytes(Rc<::bytes::Bytes>),
    /// Value of the module `datetime`.
    Moment(Rc<Moment>),
    /// List.
    List(Rc<RefCell<Vec<Self>>>),
    /// Tuple.
    Tuple(Rc<Vec<Self>>),
    /// Dict.
    Dict(Rc<RefCell<Dict>>),
    /// Set, stored as a dict without values.
    Set(Rc<RefCell<Dict>>),
    /// Range.
    Range(Rc<Range>),
    /// Slice bounds.
    Slice(Rc<[Self; 3]>),
    /// User function.
    Function(Rc<Function>),
    /// Function implemented in Rust.
    Native(&'static Native),
    /// Function bound to a receiver.
    Method(Rc<Method>),
    /// Builtin type.
    Type(BuiltinType),
    /// Class.
    Class(Rc<Class>),
    /// `list[int]` or `int | None` used as a value.
    Generic(Rc<Generic>),
    /// Class instance.
    Instance(Rc<Instance>),
    /// `super()` proxy.
    Super(Rc<Super>),
    /// `property`, `staticmethod`, or `classmethod`.
    Descriptor(Rc<Descriptor>),
    /// Module.
    Module(Rc<ModuleObject>),
    /// HTTP object.
    Host(Rc<HostObject>),
    /// Iterator.
    Iter(Rc<RefCell<Iter>>),
    /// Variable shared with closures. It never becomes visible to a program.
    Cell(Rc<RefCell<Self>>),
}

/// Longest text stored inside a `Str`, in bytes. With it a string fills one 64-byte block.
const INLINE_TEXT: usize = 24;

/// Text that needs no second allocation while it is short.
#[derive(Clone, Debug)]
enum Text {
    Short(ArrayString<INLINE_TEXT>),
    Long(String),
}

/// String that remembers its character count and its hash.
#[derive(Clone, Debug)]
pub struct Str {
    text: Text,
    /// Character count plus one, or zero when it is not known yet.
    chars: Cell<usize>,
    /// Hash, or zero when it is not known yet.
    hash: Cell<u64>,
}

impl Str {
    /// Number of characters.
    pub fn char_count(&self) -> usize {
        if self.chars.get() == 0 {
            self.chars.set(self.chars().count() + 1);
        }
        self.chars.get() - 1
    }

    /// Returns true when byte offsets equal character offsets.
    pub fn is_ascii(&self) -> bool {
        self.char_count() == self.len()
    }

    /// Appends text in place.
    pub fn push_str(&mut self, text: &str) {
        match &mut self.text {
            Text::Long(long) => long.push_str(text),
            Text::Short(short) => {
                if short.try_push_str(text).is_err() {
                    // Text that outgrows its block once is likely to keep growing.
                    let length = short.len() + text.len();
                    let growing = if short.is_empty() { 1 } else { 2 };
                    let mut long = String::with_capacity(length * growing);
                    long.push_str(short);
                    long.push_str(text);
                    self.text = Text::Long(long);
                }
            }
        }
        self.chars.set(0);
        self.hash.set(0);
    }

    /// Returns the hash, computing it with `hash` the first time.
    pub fn cached_hash(&self, hash: impl FnOnce(&str) -> u64) -> u64 {
        if self.hash.get() == 0 {
            self.hash.set(hash(self));
        }
        self.hash.get()
    }

    const fn new(text: Text) -> Self {
        Self {
            text,
            chars: Cell::new(0),
            hash: Cell::new(0),
        }
    }
}

impl Default for Str {
    fn default() -> Self {
        Self::new(Text::Short(ArrayString::new_const()))
    }
}

impl From<String> for Str {
    fn from(text: String) -> Self {
        Self::new(match ArrayString::from(&text) {
            Ok(short) => Text::Short(short),
            Err(_) => Text::Long(text),
        })
    }
}

impl From<&str> for Str {
    fn from(text: &str) -> Self {
        Self::new(
            ArrayString::from(text).map_or_else(|_| Text::Long(text.to_string()), Text::Short),
        )
    }
}

impl From<char> for Str {
    fn from(char: char) -> Self {
        Self::from(&*char.encode_utf8(&mut [0; 4]))
    }
}

impl Deref for Str {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        match &self.text {
            Text::Short(text) => text,
            Text::Long(text) => text,
        }
    }
}

impl PartialEq for Str {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

/// Interned attribute name. Equal names share one address.
#[derive(Clone, Copy, Debug)]
pub struct Sym(&'static str);

static SYMBOLS: LazyLock<Mutex<HashSet<&'static str>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

impl Sym {
    /// Interns a name.
    pub fn new(name: &str) -> Self {
        let mut symbols = SYMBOLS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = symbols.get(name) {
            return Self(known);
        }
        let name: &'static str = Box::leak(name.into());
        symbols.insert(name);
        drop(symbols);
        Self(name)
    }

    /// Returns the name.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Map keyed by interned names.
pub type SymMap<V> = hashbrown::HashMap<Sym, V>;

impl PartialEq for Sym {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for Sym {}

impl std::hash::Hash for Sym {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.as_ptr().addr().hash(state);
    }
}

/// Integer range.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    /// First value.
    pub start: i64,
    /// Exclusive end.
    pub stop: i64,
    /// Step, never zero.
    pub step: i64,
}

impl Range {
    /// Number of values.
    pub fn len(&self) -> i64 {
        let distance = if self.step > 0 {
            i128::from(self.stop) - i128::from(self.start)
        } else {
            i128::from(self.start) - i128::from(self.stop)
        };
        let step = i128::from(self.step).abs();
        i64::try_from((distance.max(0) + step - 1) / step).unwrap_or(i64::MAX)
    }
}

/// Function implemented in Rust.
///
/// Arguments arrive in the order of `params`; missing ones are `Undef`. Extra positional
/// arguments of a variadic function follow the parameters.
pub struct Native {
    /// Name.
    pub name: &'static str,
    /// Parameter names. Variadic functions accept them by keyword only.
    pub params: &'static [&'static str],
    /// Number of parameters that must be given.
    pub required: usize,
    /// Accepts any number of positional arguments.
    pub variadic: bool,
    /// Implementation.
    pub function: fn(&mut Vm, &[Value]) -> Result,
}

impl std::fmt::Debug for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<native {}>", self.name)
    }
}

/// Bytecode whose global names were resolved to slots. Workers share it.
#[derive(Debug)]
pub struct Linked {
    /// Module that the global names belong to.
    pub namespace: usize,
    /// Compiled function.
    pub chunk: Arc<Chunk>,
    /// Instructions with global slots.
    pub ops: Vec<Op>,
    /// Nested functions.
    pub functions: Vec<Arc<Self>>,
}

/// What an attribute name meant the last time an instruction used it.
#[derive(Debug, Default)]
pub struct AttrCache {
    /// Class or builtin type that was seen.
    class: Cell<u32>,
    /// Class version that was current.
    version: Cell<u32>,
    found: Cell<Found>,
    /// Function of `Found::Function`.
    function: RefCell<Option<Rc<Function>>>,
}

/// Result of a cached attribute lookup.
#[derive(Clone, Copy, Debug, Default)]
pub enum Found {
    /// Nothing cached.
    #[default]
    Nothing,
    /// Instance field at a slot.
    Field(usize),
    /// Function found in the class, see `AttrCache::function`.
    Function,
    /// Method of a builtin type.
    Native(&'static Native),
    /// `list.append`, which the instruction loop runs itself.
    ListAppend,
    /// `dict.get`, which the instruction loop runs itself.
    DictGet,
}

impl AttrCache {
    /// Returns the result remembered for a class.
    #[inline]
    pub const fn find(&self, class: u32, version: u32) -> Found {
        if self.class.get() == class && self.version.get() == version {
            self.found.get()
        } else {
            Found::Nothing
        }
    }

    /// Returns the function of `Found::Function`.
    #[inline]
    pub fn function(&self) -> Option<Rc<Function>> {
        self.function.borrow().clone()
    }

    /// Remembers a result.
    pub fn remember(&self, class: u32, version: u32, found: Found) {
        self.class.set(class);
        self.version.set(version);
        self.found.set(found);
    }

    /// Remembers a function of a class.
    pub fn remember_function(&self, class: u32, version: u32, function: &Rc<Function>) {
        self.remember(class, version, Found::Function);
        let old = self.function.replace(Some(Rc::clone(function)));
        drop(old);
    }
}

/// Function code prepared for one interpreter.
#[derive(Debug)]
pub struct Code {
    /// Shared part.
    pub linked: Arc<Linked>,
    /// Copy of the instructions, one step closer than the shared ones.
    pub ops: Box<[Op]>,
    /// Registers of parameters and local variables.
    pub locals: usize,
    /// Number of registers in a frame.
    pub registers: usize,
    /// Number of parameters.
    pub arity: usize,
    /// Constants.
    pub constants: Vec<Value>,
    /// Interned names.
    pub names: Vec<Sym>,
    /// Attribute caches, one for each name.
    pub caches: Vec<AttrCache>,
    /// Nested functions, prepared on first use.
    pub functions: Vec<OnceCell<Rc<Self>>>,
    /// Number of arguments that needs no binding. No call has `usize::MAX` arguments.
    pub exact: usize,
    /// Some parameter has a checked type.
    pub typed: bool,
    /// Whether the function can run on plain integers.
    pub plan: RefCell<Plan>,
}

impl Code {
    /// Prepares linked code.
    pub fn new(linked: Arc<Linked>) -> Self {
        let chunk = &linked.chunk;
        Self {
            ops: linked.ops.clone().into_boxed_slice(),
            locals: usize::from(chunk.locals),
            registers: usize::from(chunk.registers),
            arity: chunk.params.len(),
            constants: chunk.constants.iter().map(Value::from_constant).collect(),
            names: chunk.names.iter().map(|name| Sym::new(name)).collect(),
            caches: chunk.names.iter().map(|_| AttrCache::default()).collect(),
            functions: chunk.functions.iter().map(|_| OnceCell::new()).collect(),
            exact: if chunk
                .params
                .iter()
                .all(|param| param.kind == ParamKind::Normal)
            {
                chunk.params.len()
            } else {
                usize::MAX
            },
            plan: RefCell::default(),
            typed: chunk.params.iter().any(|param| !param.ty.is_any()),
            linked,
        }
    }

    /// Returns a prepared nested function.
    pub fn function(&self, index: usize) -> Rc<Self> {
        Rc::clone(
            self.functions[index]
                .get_or_init(|| Rc::new(Self::new(Arc::clone(&self.linked.functions[index])))),
        )
    }

    /// Function name.
    pub fn name(&self) -> &str {
        &self.linked.chunk.name
    }
}

/// User function with its captured variables.
#[derive(Debug)]
pub struct Function {
    /// Code.
    pub code: Rc<Code>,
    /// Default argument values.
    pub defaults: RefCell<Vec<Value>>,
    /// Captured variables.
    pub cells: Vec<Rc<RefCell<Value>>>,
    /// Class whose body defined the function, used by `super()`.
    pub owner: RefCell<Option<Weak<Class>>>,
}

/// Function bound to its first argument.
#[derive(Debug)]
pub struct Method {
    /// First argument.
    pub receiver: Value,
    /// Function.
    pub function: Value,
}

/// `super()` proxy.
#[derive(Debug)]
pub struct Super {
    /// Method receiver.
    pub receiver: Value,
    /// Class whose bases are searched.
    pub owner: Rc<Class>,
}

/// Kind of a class attribute wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorKind {
    /// Computed attribute.
    Property,
    /// Function without a receiver.
    Static,
    /// Function that receives the class.
    Class,
}

/// Class attribute wrapper.
#[derive(Debug)]
pub struct Descriptor {
    /// Kind.
    pub kind: DescriptorKind,
    /// Wrapped function.
    pub function: Value,
}

/// Field names of a class and their positions in each instance.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    slots: SymMap<usize>,
    /// Names by position.
    pub names: Vec<Sym>,
    /// Declared types by position.
    types: Vec<Option<Type>>,
}

/// Builtin type with element types, or a union when there is no base.
#[derive(Debug)]
pub struct Generic {
    /// `list`, `set`, `dict`, or `tuple`.
    pub base: Option<BuiltinType>,
    /// Types in brackets, or members of the union.
    pub args: Vec<Value>,
}

/// Field of a data class.
#[derive(Clone, Debug)]
pub struct DataField {
    /// Name.
    pub name: String,
    /// The constructor takes it.
    pub init: bool,
    /// The constructor has no default for it.
    pub required: bool,
}

/// Field that a class declares with a type.
#[derive(Clone, Debug)]
pub struct Field {
    /// Name.
    pub name: Sym,
    /// Type of every value stored in the field.
    pub ty: Type,
    /// Declared in the class body, so that `dataclass` uses it.
    pub in_body: bool,
}

impl Layout {
    /// Position of a field.
    pub fn slot(&self, name: Sym) -> Option<usize> {
        self.slots.get(&name).copied()
    }

    /// Adds a field and returns its position.
    fn add(&mut self, name: Sym, ty: Option<Type>) -> usize {
        let slot = self.names.len();
        self.slots.insert(name, slot);
        self.names.push(name);
        self.types.push(ty);
        slot
    }
}

/// Class.
#[derive(Debug)]
pub struct Class {
    /// Name.
    pub name: String,
    /// Unique number, used by attribute caches.
    pub id: u32,
    /// Direct bases.
    pub bases: Vec<Rc<Self>>,
    /// Ancestors in lookup order, without the class itself.
    pub ancestors: Vec<Rc<Self>>,
    /// Methods and class attributes.
    pub members: RefCell<SymMap<Value>>,
    /// Instance field layout.
    pub layout: RefCell<Layout>,
    /// Fields that this class declares itself.
    pub fields: RefCell<Vec<Field>>,
    /// Writes to fields need a check, here or because of an ancestor.
    pub guarded: Cell<bool>,
    /// Fields cannot be written after the constructor.
    pub frozen: Cell<bool>,
    /// Fields of a data class, in order.
    pub data: RefCell<Option<Rc<Vec<DataField>>>>,
    /// Module that defines the class. Names in field types belong to it.
    pub namespace: Cell<usize>,
    /// Derives from `BaseException`.
    pub is_exception: bool,
}

impl Class {
    /// Finds a member in the class or its ancestors.
    pub fn lookup(&self, name: &str) -> Option<Value> {
        self.lookup_sym(Sym::new(name))
    }

    /// Finds a member by interned name.
    pub fn lookup_sym(&self, name: Sym) -> Option<Value> {
        if let Some(value) = self.members.borrow().get(&name) {
            return Some(value.clone());
        }
        self.ancestors
            .iter()
            .find_map(|class| class.members.borrow().get(&name).cloned())
    }

    /// Returns the declared type of a field.
    pub fn field_type(&self, name: Sym) -> Option<Type> {
        self.declared(name).map(|(_, ty)| ty)
    }

    /// Returns the declared type of a field and the ancestor that declares it, if it is not
    /// the class itself.
    pub fn declared(&self, name: Sym) -> Option<(Option<Rc<Self>>, Type)> {
        let find = |class: &Self| {
            let fields = class.fields.borrow();
            let field = fields.iter().find(|field| field.name == name);
            field.map(|field| field.ty.clone())
        };
        if let Some(ty) = find(self) {
            return Some((None, ty));
        }
        self.ancestors
            .iter()
            .find_map(|class| find(class).map(|ty| (Some(Rc::clone(class)), ty)))
    }

    /// Returns the fields of a data class, also when an ancestor is one.
    pub fn data(&self) -> Option<Rc<Vec<DataField>>> {
        let own = self.data.borrow().clone();
        own.or_else(|| {
            let mut data = self.ancestors.iter().map(|class| class.data.borrow());
            data.find_map(|data| data.clone())
        })
    }

    /// Returns the position of a field, adding it when it is new.
    pub fn slot(&self, name: Sym) -> usize {
        let known = self.layout.borrow().slot(name);
        known.unwrap_or_else(|| {
            let ty = self.field_type(name);
            self.layout.borrow_mut().add(name, ty)
        })
    }

    /// Returns whether a field of a guarded class may hold a value.
    pub fn accepts(&self, slot: usize, value: &Value) -> bool {
        !self.frozen.get()
            && match self.layout.borrow().types.get(slot) {
                Some(Some(ty)) => matches_type(value, ty),
                _ => true,
            }
    }

    /// Declares a field.
    pub fn declare(&self, field: Field) {
        self.guarded.set(true);
        let mut fields = self.fields.borrow_mut();
        if let Some(known) = fields.iter_mut().find(|known| known.name == field.name) {
            *known = field;
        } else {
            fields.push(field);
        }
    }

    /// Returns true for the class itself and its ancestors.
    pub fn inherits(&self, other: &Self) -> bool {
        self.id == other.id || self.ancestors.iter().any(|class| class.id == other.id)
    }

    /// Returns true when the class or an ancestor has this name.
    pub fn inherits_name(&self, name: &str) -> bool {
        self.name == name || self.ancestors.iter().any(|class| class.name == name)
    }
}

/// Class instance.
#[derive(Debug)]
pub struct Instance {
    /// Class.
    pub class: Rc<Class>,
    /// Field values by layout position.
    pub fields: RefCell<Vec<Value>>,
    /// Where an exception was raised, kept so that raising it again reports the origin.
    pub origin: RefCell<Option<Box<Origin>>>,
}

impl Instance {
    /// Creates an instance without fields.
    pub const fn new(class: Rc<Class>) -> Self {
        Self {
            class,
            fields: RefCell::new(Vec::new()),
            origin: RefCell::new(None),
        }
    }

    /// Reads a field.
    pub fn field(&self, name: Sym) -> Option<Value> {
        let slot = self.class.layout.borrow().slot(name)?;
        self.field_at(slot)
    }

    /// Reads a field by position.
    pub fn field_at(&self, slot: usize) -> Option<Value> {
        match self.fields.borrow().get(slot) {
            None | Some(Value::Undef) => None,
            Some(value) => Some(value.clone()),
        }
    }

    /// Writes a field by position.
    pub fn set_field_at(&self, slot: usize, value: Value) {
        let old = {
            let mut fields = self.fields.borrow_mut();
            if slot >= fields.len() {
                fields.resize(slot + 1, Value::Undef);
            }
            std::mem::replace(&mut fields[slot], value)
        };
        drop(old);
    }

    /// Writes a field.
    pub fn set_field(&self, name: Sym, value: Value) {
        let slot = self.class.slot(name);
        self.set_field_at(slot, value);
    }
}

/// Contents of a module object.
#[derive(Debug)]
pub enum ModuleKind {
    /// Module implemented in Rust.
    Native(HashMap<&'static str, Value>),
    /// Module written in the language, identified by its namespace.
    User(usize),
}

/// Module.
#[derive(Debug)]
pub struct ModuleObject {
    /// Name.
    pub name: String,
    /// Contents.
    pub kind: ModuleKind,
}

/// Iterator state.
#[derive(Debug)]
pub enum Iter {
    /// Integers.
    Range {
        /// Next value.
        next: i64,
        /// Remaining count.
        remaining: i64,
        /// Step.
        step: i64,
    },
    /// List items.
    List(Rc<RefCell<Vec<Value>>>, usize),
    /// Tuple items.
    Tuple(Rc<Vec<Value>>, usize),
    /// Characters, by byte offset.
    Str(Rc<Str>, usize),
    /// Bytes, by position.
    Bytes(Rc<::bytes::Bytes>, usize),
    /// Dict keys or set items: container, position, and expected length.
    Keys(Rc<RefCell<Dict>>, usize, usize),
    /// `enumerate`.
    Enumerate(Value, i64),
    /// `zip`.
    Zip(Vec<Value>),
    /// `map`.
    Map(Value, Vec<Value>),
    /// `filter`.
    Filter(Value, Value),
    /// Object with `__next__`.
    Object(Value),
}

/// Builtin type object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum BuiltinType {
    /// `int`
    Int = 1,
    /// `float`
    Float,
    /// `str`
    Str,
    /// `bool`
    Bool,
    /// `NoneType`
    NoneType,
    /// `list`
    List,
    /// `tuple`
    Tuple,
    /// `dict`
    Dict,
    /// `set`
    Set,
    /// `range`
    Range,
    /// `slice`
    Slice,
    /// `function`
    Function,
    /// `type`
    Type,
    /// `object`
    Object,
    /// `module`
    Module,
    /// `iterator`
    Iterator,
    /// `bytes`
    Bytes,
    /// `datetime.datetime`
    DateTime,
    /// `datetime.date`
    Date,
    /// `datetime.time`
    Time,
    /// `datetime.timedelta`
    TimeDelta,
    /// `datetime.timezone`
    TimeZone,
    /// `zoneinfo.ZoneInfo`
    ZoneInfo,
    /// `http.Client`
    Client,
    /// `http.Request`
    Request,
    /// Http response.
    Response,
    /// Work that was not awaited.
    Pending,
    /// `postgres.Pool`
    Pool,
    /// Postgres transaction.
    Transaction,
    /// Text file.
    TextFile,
    /// File of bytes, for reading.
    FileReader,
    /// File of bytes, for writing.
    FileWriter,
    /// Random generator.
    Random,
    /// Hashlib object.
    Hash,
    /// Hmac object.
    Hmac,
    /// `re.Pattern`
    Pattern,
    /// `re.Match`
    Match,
}

impl BuiltinType {
    /// Type of a value of the module `datetime`.
    pub const fn of_moment(kind: Kind) -> Self {
        match kind {
            Kind::DateTime => Self::DateTime,
            Kind::Date => Self::Date,
            Kind::Time => Self::Time,
            Kind::Delta => Self::TimeDelta,
            Kind::Zone => Self::TimeZone,
            Kind::ZoneInfo => Self::ZoneInfo,
        }
    }

    /// Kind of a type of the module `datetime`.
    pub const fn moment(self) -> Option<Kind> {
        Some(match self {
            Self::DateTime => Kind::DateTime,
            Self::Date => Kind::Date,
            Self::Time => Kind::Time,
            Self::TimeDelta => Kind::Delta,
            Self::TimeZone => Kind::Zone,
            Self::ZoneInfo => Kind::ZoneInfo,
            _ => return None,
        })
    }

    /// Returns whether every value of this type also belongs to `base`.
    pub fn is_a(self, base: Self) -> bool {
        self == base
            || matches!(
                (self, base),
                (_, Self::Object) | (Self::Bool, Self::Int) | (Self::DateTime, Self::Date)
            )
    }

    /// Type name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Float => "float",
            Self::Str => "str",
            Self::Bool => "bool",
            Self::NoneType => "NoneType",
            Self::List => "list",
            Self::Tuple => "tuple",
            Self::Dict => "dict",
            Self::Set => "set",
            Self::Range => "range",
            Self::Slice => "slice",
            Self::Function => "function",
            Self::Type => "type",
            Self::Object => "object",
            Self::Module => "module",
            Self::Iterator => "iterator",
            Self::Bytes => "bytes",
            Self::DateTime => Kind::DateTime.name(),
            Self::Date => Kind::Date.name(),
            Self::Time => Kind::Time.name(),
            Self::TimeDelta => Kind::Delta.name(),
            Self::TimeZone => Kind::Zone.name(),
            Self::ZoneInfo => Kind::ZoneInfo.name(),
            Self::Client => "Client",
            Self::Request => "Request",
            Self::Response => "Response",
            Self::Pending => "Pending",
            Self::Pool => "Pool",
            Self::Transaction => "Transaction",
            Self::TextFile => "TextIOWrapper",
            Self::FileReader => "BufferedReader",
            Self::FileWriter => "BufferedWriter",
            Self::Random => "Random",
            Self::Hash => "HASH",
            Self::Hmac => "HMAC",
            Self::Pattern => "Pattern",
            Self::Match => "Match",
        }
    }
}

impl Value {
    /// Returns true when the value owns nothing.
    #[inline]
    pub const fn is_plain(&self) -> bool {
        matches!(
            self,
            Self::Undef | Self::None | Self::Bool(_) | Self::Int(_) | Self::Float(_)
        )
    }

    /// Clones the value, with a short path for numbers.
    #[inline]
    pub fn copied(&self) -> Self {
        match self {
            Self::Int(value) => Self::Int(*value),
            Self::Float(value) => Self::Float(*value),
            value => value.clone(),
        }
    }

    /// Creates a string.
    pub fn str(text: impl Into<Str>) -> Self {
        Self::Str(Rc::new(text.into()))
    }

    /// Creates a list.
    pub fn list(items: Vec<Self>) -> Self {
        Self::List(Rc::new(RefCell::new(items)))
    }

    /// Creates a tuple.
    pub fn tuple(items: Vec<Self>) -> Self {
        Self::Tuple(Rc::new(items))
    }

    /// Creates a dict.
    pub fn dict(items: Dict) -> Self {
        Self::Dict(Rc::new(RefCell::new(items)))
    }

    /// Creates a set.
    pub fn set(items: Dict) -> Self {
        Self::Set(Rc::new(RefCell::new(items)))
    }

    /// Creates an iterator.
    pub fn iter(state: Iter) -> Self {
        Self::Iter(Rc::new(RefCell::new(state)))
    }

    /// Creates an integer, using the 64-bit form when the number fits.
    pub fn big(number: BigInt) -> Self {
        i64::try_from(&number).map_or_else(|_| Self::Big(Rc::new(number)), Self::Int)
    }

    /// Creates an integer from a length.
    pub fn len(length: usize) -> Self {
        Self::Int(i64::try_from(length).unwrap_or(i64::MAX))
    }

    fn from_constant(constant: &rsl_bytecode::Constant) -> Self {
        use rsl_bytecode::Constant;
        match constant {
            Constant::None => Self::None,
            Constant::Bool(value) => Self::Bool(*value),
            Constant::Int(value) => Self::Int(*value),
            Constant::BigInt(text) => text
                .parse()
                .map_or(Self::Int(0), |number: BigInt| Self::big(number)),
            Constant::Float(value) => Self::Float(*value),
            Constant::String(text) => Self::str(text.as_str()),
            Constant::Bytes(value) => crate::bytes::value(value.clone()),
        }
    }

    /// Builtin type of the value.
    pub fn builtin_type(&self) -> BuiltinType {
        match self {
            Self::Undef | Self::None => BuiltinType::NoneType,
            Self::Bool(_) => BuiltinType::Bool,
            Self::Int(_) | Self::Big(_) => BuiltinType::Int,
            Self::Float(_) => BuiltinType::Float,
            Self::Str(_) => BuiltinType::Str,
            Self::Bytes(_) => BuiltinType::Bytes,
            Self::Moment(moment) => BuiltinType::of_moment(moment.kind()),
            Self::List(_) => BuiltinType::List,
            Self::Tuple(_) => BuiltinType::Tuple,
            Self::Dict(_) => BuiltinType::Dict,
            Self::Set(_) => BuiltinType::Set,
            Self::Range(_) => BuiltinType::Range,
            Self::Slice(_) => BuiltinType::Slice,
            Self::Function(_) | Self::Native(_) | Self::Method(_) => BuiltinType::Function,
            Self::Type(_) | Self::Class(_) | Self::Generic(_) => BuiltinType::Type,
            Self::Instance(_) | Self::Super(_) | Self::Descriptor(_) | Self::Cell(_) => {
                BuiltinType::Object
            }
            Self::Module(_) => BuiltinType::Module,
            Self::Host(object) => object.kind(),
            Self::Iter(_) => BuiltinType::Iterator,
        }
    }

    /// Type name shown to programs.
    pub fn type_name(&self) -> String {
        match self {
            Self::None => "None".to_string(),
            Self::Instance(instance) => instance.class.name.clone(),
            other => other.builtin_type().name().to_string(),
        }
    }

    /// Truth of builtin values. Instances may override it, see `Vm::truthy`.
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Undef | Self::None => false,
            Self::Bool(value) => *value,
            Self::Int(value) => *value != 0,
            Self::Float(value) => *value != 0.0,
            Self::Str(value) => !value.is_empty(),
            Self::Bytes(value) => !value.is_empty(),
            Self::Moment(moment) => moment.is_truthy(),
            Self::List(value) => !value.borrow().is_empty(),
            Self::Tuple(value) => !value.is_empty(),
            Self::Dict(value) | Self::Set(value) => !value.borrow().is_empty(),
            Self::Range(value) => value.len() != 0,
            _ => true,
        }
    }

    /// Equality of builtin values. Instances compare by identity here.
    pub fn equals(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::None, Self::None) => true,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            (Self::Moment(a), Self::Moment(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Big(a), Self::Big(b)) => a == b,
            (Self::List(a), Self::List(b)) => {
                Rc::ptr_eq(a, b) || slices_equal(&a.borrow(), &b.borrow())
            }
            (Self::Tuple(a), Self::Tuple(b)) => Rc::ptr_eq(a, b) || slices_equal(a, b),
            (Self::Dict(a), Self::Dict(b)) => {
                Rc::ptr_eq(a, b) || {
                    let (a, b) = (a.borrow(), b.borrow());
                    a.len() == b.len()
                        && a.iter().all(|(key, value)| {
                            matches!(b.get(key), Ok(Some(other)) if value.equals(other))
                        })
                }
            }
            (Self::Set(a), Self::Set(b)) => {
                Rc::ptr_eq(a, b) || {
                    let (a, b) = (a.borrow(), b.borrow());
                    a.len() == b.len()
                        && a.iter()
                            .all(|(key, _)| b.contains(key).is_ok_and(|found| found))
                }
            }
            (Self::Range(a), Self::Range(b)) => {
                a.len() == b.len()
                    && (a.len() == 0 || (a.start == b.start && (a.len() == 1 || a.step == b.step)))
            }
            (Self::Method(a), Self::Method(b)) => {
                a.receiver.is(&b.receiver) && a.function.is(&b.function)
            }
            _ => match (self.number(), other.number()) {
                (Some(a), Some(b)) => a.compare(&b) == Some(std::cmp::Ordering::Equal),
                _ => self.is(other),
            },
        }
    }

    /// Identity.
    pub fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, Self::None) | (Self::Undef, Self::Undef) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Big(a), Self::Big(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => Rc::ptr_eq(a, b),
            (Self::Moment(a), Self::Moment(b)) => Rc::ptr_eq(a, b),
            (Self::List(a), Self::List(b)) => Rc::ptr_eq(a, b),
            (Self::Tuple(a), Self::Tuple(b)) => Rc::ptr_eq(a, b),
            (Self::Dict(a), Self::Dict(b)) | (Self::Set(a), Self::Set(b)) => Rc::ptr_eq(a, b),
            (Self::Range(a), Self::Range(b)) => Rc::ptr_eq(a, b),
            (Self::Function(a), Self::Function(b)) => Rc::ptr_eq(a, b),
            (Self::Native(a), Self::Native(b)) => std::ptr::eq(*a, *b),
            (Self::Method(a), Self::Method(b)) => Rc::ptr_eq(a, b),
            (Self::Type(a), Self::Type(b)) => a == b,
            (Self::Class(a), Self::Class(b)) => a.id == b.id,
            (Self::Instance(a), Self::Instance(b)) => Rc::ptr_eq(a, b),
            (Self::Module(a), Self::Module(b)) => Rc::ptr_eq(a, b),
            (Self::Host(a), Self::Host(b)) => Rc::ptr_eq(a, b),
            (Self::Iter(a), Self::Iter(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

fn slices_equal(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.equals(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_stay_compact() {
        assert_eq!(size_of::<Value>(), 16);
    }

    #[test]
    fn strings_fill_one_block() {
        assert!(size_of::<Str>() + 2 * size_of::<usize>() <= 64);
    }

    #[test]
    fn short_text_becomes_long() {
        let mut text = Str::from("é".repeat(10));
        assert_eq!((text.len(), text.char_count()), (20, 10));
        let before = text.cached_hash(|text| text.len() as u64);
        text.push_str("abcdef");
        assert_eq!((text.len(), text.char_count()), (26, 16));
        assert_ne!(before, text.cached_hash(|text| text.len() as u64));
        assert_eq!(&*text, "ééééééééééabcdef");
    }

    #[test]
    fn range_length_handles_extremes() {
        let range = |start, stop, step| Range { start, stop, step }.len();
        assert_eq!(range(0, 10, 3), 4);
        assert_eq!(range(10, 0, -3), 4);
        assert_eq!(range(5, 5, 1), 0);
        assert_eq!(range(i64::MIN, i64::MAX, i64::MAX), 3);
    }
}
