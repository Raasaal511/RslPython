//! File objects: `open()`, `print(file=...)`, and the standard streams.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::rc::{Rc, Weak};

use memchr::{memchr, memchr2, memmem};

use crate::builtins::{given, natives, option, print_line};
use crate::bytes::{self, Encoding, Errors};
use crate::error::{Raise, Result, io_error, raise, type_error, value_error};
use crate::http::{self, this_file};
use crate::interp::Vm;
use crate::number::Number;
use crate::value::{BuiltinType, Native, Value};

/// Bytes that one read from a file takes at once.
const CHUNK: usize = 64 * 1024;
const CLOSED: &str = "I/O operation on closed file.";

thread_local! {
    /// Files that may hold written data. The end of a run flushes them, because the command line
    /// never drops the interpreter.
    static OPEN: RefCell<Vec<Weak<File>>> = const { RefCell::new(Vec::new()) };
}

/// Writes the data of every file that is still open on this thread.
pub fn flush_all() {
    OPEN.with(|open| {
        open.borrow_mut().retain(|weak| {
            weak.upgrade().is_some_and(|file| {
                let _ = file.flush_buffer();
                file.is_open()
            })
        });
    });
}

fn register(file: &Rc<File>) {
    OPEN.with(|open| {
        let mut open = open.borrow_mut();
        // Closed files leave the list when it is about to grow.
        if open.len() == open.capacity() && open.len() >= 64 {
            open.retain(|weak| weak.upgrade().is_some_and(|file| file.is_open()));
        }
        open.push(Rc::downgrade(file));
    });
}

/// Standard input, which shares its buffer with `input()`.
pub fn stdin() -> Value {
    let reader = Reader::new(Source::Stdin, "<stdin>");
    standard("<stdin>", "r", State::Reader(reader))
}

/// Standard output, where `print` writes too.
pub fn stdout() -> Value {
    standard("<stdout>", "w", State::Writer(Sink::Stdout))
}

/// Standard error.
pub fn stderr() -> Value {
    standard("<stderr>", "w", State::Writer(Sink::Stderr))
}

/// Methods of file objects.
pub static METHODS: &[Native] = natives! {
    "__enter__"("self") 1 |_, args| {
        this_file(args)?.ensure_open()?;
        Ok(args[0].clone())
    };
    "__exit__"("self", "kind", "value", "trace") 4 |vm, args| {
        this_file(args)?.close(vm)?;
        Ok(Value::Bool(false))
    };
    "__iter__"("self") 1 |_, args| {
        this_file(args)?.ensure_open()?;
        Ok(args[0].clone())
    };
    "__next__"("self") 1 |_, args| {
        this_file(args)?
            .next_line()?
            .ok_or_else(|| raise("StopIteration", ""))
    };
    "close"("self") 1 |vm, args| this_file(args)?.close(vm).map(|()| Value::None);
    "flush"("self") 1 |vm, args| this_file(args)?.flush(vm).map(|()| Value::None);
    "read"("self", "size") 1 |_, args| {
        let size = size(given(args, 1))?;
        this_file(args)?.read(size)
    };
    "readable"("self") 1 |_, args| this_file(args)?.can(false).map(Value::Bool);
    "readline"("self") 1 |_, args| this_file(args)?.readline();
    "readlines"("self") 1 |_, args| this_file(args)?.readlines();
    "writable"("self") 1 |_, args| this_file(args)?.can(true).map(Value::Bool);
    "write"("self", "data") 2 |vm, args| this_file(args)?.write(vm, &args[1]);
    "writelines"("self", "lines") 2 |vm, args| {
        let file = this_file(args)?;
        file.ensure_open()?;
        let lines = vm.iterator(&args[1])?;
        while let Some(line) = vm.next(&lines)? {
            file.write(vm, &line)?;
        }
        Ok(Value::None)
    };
};

/// Implements the builtin `open`.
pub fn open(_: &mut Vm, args: &[Value]) -> Result {
    let path = match &args[0] {
        Value::Str(path) => path.to_string(),
        other => {
            return Err(type_error(format!(
                "expected str, bytes or os.PathLike object, not {}",
                other.type_name()
            )));
        }
    };
    let mode_text = given(args, 1).map_or(Ok("r".into()), |mode| {
        argument(mode, "mode", "str").map(|mode| mode.to_string())
    })?;
    let mode = Mode::parse(&mode_text)?;
    // Buffering is accepted and ignored.
    if let Some(buffering) = given(args, 2)
        && !matches!(buffering.number(), Some(Number::Int(_)))
    {
        return Err(type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            buffering.type_name()
        )));
    }
    let encoding = optional_text(args, 3, "encoding")?;
    let errors = optional_text(args, 4, "errors")?;
    let newline = optional_text(args, 5, "newline")?;
    if mode.binary {
        for (name, value) in [
            ("an encoding", &encoding),
            ("an errors", &errors),
            ("a newline", &newline),
        ] {
            if value.is_some() {
                return Err(value_error(format!(
                    "binary mode doesn't take {name} argument"
                )));
            }
        }
    }
    let codec = if mode.binary {
        None
    } else {
        Some(Codec::new(
            encoding.as_deref(),
            errors.as_deref(),
            newline.as_deref(),
        )?)
    };
    let state = if mode.kind == 'r' {
        let file = open_reader(&path)?;
        State::Reader(Reader::new(
            Source::File(BufReader::with_capacity(CHUNK, file)),
            &path,
        ))
    } else {
        let file = open_writer(&path, mode.kind)?;
        State::Writer(Sink::File(BufWriter::new(file)))
    };
    let mode_name = if mode.binary {
        format!("{}b", mode.kind)
    } else {
        mode_text
    };
    Ok(make(&path, &mode_name, codec, state))
}

/// Writes the text of `print(file=...)`. Other objects get every piece in its own call, as in Python.
pub fn print_to(
    vm: &mut Vm,
    file: &Value,
    items: &[Value],
    (separator, end): (&str, &str),
    flush: bool,
) -> Result<()> {
    let target = match file {
        Value::Host(object) => object.file(),
        _ => None,
    };
    if let Some(target) = target {
        let line = print_line(vm, items, separator, end)?;
        target.write_text(vm, &line)?;
        return if flush { target.flush(vm) } else { Ok(()) };
    }
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            vm.call_method(file, "write", vec![Value::str(separator)])?;
        }
        let piece = vm.str(item)?;
        vm.call_method(file, "write", vec![Value::str(piece)])?;
    }
    vm.call_method(file, "write", vec![Value::str(end)])?;
    if flush {
        vm.call_method(file, "flush", Vec::new())?;
    }
    Ok(())
}

/// Reads the argument of `read`.
fn size(value: Option<&Value>) -> Result<Option<usize>> {
    let Some(value) = value.filter(|value| !matches!(value, Value::None)) else {
        return Ok(None);
    };
    match value.number() {
        Some(Number::Int(size)) => Ok(usize::try_from(size).ok()),
        _ => Err(type_error(format!(
            "argument should be integer or None, not '{}'",
            value.type_name()
        ))),
    }
}

fn argument(value: &Value, what: &str, expected: &str) -> Result<Rc<crate::value::Str>> {
    match value {
        Value::Str(text) => Ok(Rc::clone(text)),
        other => Err(type_error(format!(
            "open() argument '{what}' must be {expected}, not {}",
            other.type_name()
        ))),
    }
}

fn optional_text(args: &[Value], index: usize, what: &str) -> Result<Option<String>> {
    option(args, index)
        .map(|value| argument(value, what, "str or None").map(|text| text.to_string()))
        .transpose()
}

// Modes -----------------------------------------------------------------------------------------

struct Mode {
    /// One of `r`, `w`, `a`, and `x`.
    kind: char,
    binary: bool,
}

impl Mode {
    fn parse(text: &str) -> Result<Self> {
        let invalid = || value_error(format!("invalid mode: '{text}'"));
        let mut seen = String::new();
        for letter in text.chars() {
            if !"axrwbt+".contains(letter) || seen.contains(letter) {
                return Err(invalid());
            }
            seen.push(letter);
        }
        if seen.contains('b') && seen.contains('t') {
            return Err(value_error("can't have text and binary mode at once"));
        }
        let kinds: Vec<char> = seen
            .chars()
            .filter(|letter| "arwx".contains(*letter))
            .collect();
        let [kind] = kinds[..] else {
            return Err(if kinds.is_empty() {
                value_error(
                    "Must have exactly one of create/read/write/append mode and at most one plus",
                )
            } else {
                value_error("must have exactly one of create/read/write/append mode")
            });
        };
        if seen.contains('+') {
            return Err(value_error(
                "mode '+' is not supported, open a file for reading or for writing",
            ));
        }
        Ok(Self {
            kind,
            binary: seen.contains('b'),
        })
    }
}

fn open_reader(path: &str) -> Result<fs::File> {
    let file = fs::File::open(path).map_err(|error| io_error(path, &error))?;
    if file.metadata().is_ok_and(|meta| meta.is_dir()) {
        let error = if cfg!(unix) {
            io::Error::from_raw_os_error(21)
        } else {
            io::ErrorKind::IsADirectory.into()
        };
        return Err(io_error(path, &error));
    }
    Ok(file)
}

fn open_writer(path: &str, kind: char) -> Result<fs::File> {
    let mut options = OpenOptions::new();
    match kind {
        'w' => options.write(true).create(true).truncate(true),
        'a' => options.append(true).create(true),
        _ => options.write(true).create_new(true),
    };
    options.open(path).map_err(|error| io_error(path, &error))
}

// Text ------------------------------------------------------------------------------------------

/// What a text file does with line ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Newline {
    /// `\n`, `\r\n` and `\r` all read as `\n`.
    Translate,
    /// Lines end at any of them, and they stay as they are.
    Keep,
    /// Lines end at this text only. It is written for `\n`.
    Fixed(&'static str),
}

impl Newline {
    fn find(name: Option<&str>) -> Result<Self> {
        Ok(match name {
            None => Self::Translate,
            Some("") => Self::Keep,
            Some("\n") => Self::Fixed("\n"),
            Some("\r") => Self::Fixed("\r"),
            Some("\r\n") => Self::Fixed("\r\n"),
            Some(other) => return Err(value_error(format!("illegal newline value: {other}"))),
        })
    }

    /// Changes `\n` of a program into what the file wants.
    fn for_writing(self, text: &str) -> Cow<'_, str> {
        match self {
            Self::Fixed(end) if end != "\n" && text.contains('\n') => {
                Cow::Owned(text.replace('\n', end))
            }
            _ => Cow::Borrowed(text),
        }
    }
}

struct Codec {
    /// Name as the program wrote it.
    label: String,
    encoding: Encoding,
    errors: Errors,
    newline: Newline,
}

impl Codec {
    fn new(encoding: Option<&str>, errors: Option<&str>, newline: Option<&str>) -> Result<Self> {
        let label = encoding.unwrap_or("UTF-8");
        Ok(Self {
            label: label.to_string(),
            encoding: Encoding::find(label)?,
            errors: Errors::find(errors.unwrap_or("strict"))?,
            newline: Newline::find(newline)?,
        })
    }
}

/// Position of the end of the first line of `text`, counted from `from`. When the line is not
/// complete, tells where to look again after more text came.
fn line_end(
    text: &str,
    from: usize,
    newline: Newline,
    eof: bool,
) -> std::result::Result<usize, usize> {
    let bytes = text.as_bytes();
    let rest = &bytes[from..];
    match newline {
        Newline::Translate => memchr(b'\n', rest)
            .map(|at| from + at + 1)
            .ok_or(bytes.len()),
        Newline::Keep => {
            let Some(at) = memchr2(b'\n', b'\r', rest).map(|at| from + at) else {
                return Err(bytes.len());
            };
            match (bytes[at], bytes.get(at + 1)) {
                (b'\r', Some(b'\n')) => Ok(at + 2),
                (b'\r', None) if !eof => Err(at),
                _ => Ok(at + 1),
            }
        }
        Newline::Fixed(end) => memmem::find(rest, end.as_bytes())
            .map(|at| from + at + end.len())
            .ok_or_else(|| bytes.len().saturating_sub(end.len() - 1).max(from)),
    }
}

/// Length of the part of `bytes` that does not end inside a character.
const fn complete_utf8(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => bytes.len(),
    }
}

// Reading ---------------------------------------------------------------------------------------

enum Source {
    File(BufReader<fs::File>),
    /// Standard input, shared with `input()`.
    Stdin,
}

impl Source {
    fn with_buffer<T>(&mut self, work: impl FnOnce(&mut dyn BufRead) -> T) -> T {
        match self {
            Self::File(reader) => work(reader),
            Self::Stdin => work(&mut io::stdin().lock()),
        }
    }

    /// Reads what the next step of decoding needs: a part of the file, or a line of the input
    /// so that `input()` does not miss anything.
    fn chunk(&mut self, out: &mut Vec<u8>) -> io::Result<usize> {
        match self {
            Self::File(reader) => {
                let buffer = reader.fill_buf()?;
                let taken = buffer.len().min(CHUNK);
                out.extend_from_slice(&buffer[..taken]);
                reader.consume(taken);
                Ok(taken)
            }
            Self::Stdin => io::stdin().lock().read_until(b'\n', out),
        }
    }
}

struct Reader {
    source: Source,
    name: String,
    /// Decoded text that was not read yet starts at `pos`.
    pending: String,
    pos: usize,
    /// Start of a character that ended the last chunk.
    carry: Vec<u8>,
    /// The last text ended with `\r`, so a `\n` at the start of the next belongs to it.
    after_cr: bool,
    eof: bool,
}

impl Reader {
    fn new(source: Source, name: &str) -> Self {
        Self {
            source,
            name: name.to_string(),
            pending: String::new(),
            pos: 0,
            carry: Vec::new(),
            after_cr: false,
            eof: false,
        }
    }

    fn failed(&self, error: &io::Error) -> Box<Raise> {
        io_error(&self.name, error)
    }

    /// Decodes one more chunk. Returns the number of characters that came.
    fn fill(&mut self, codec: &Codec) -> Result<usize> {
        if self.eof {
            return Ok(0);
        }
        self.pending.drain(..self.pos);
        self.pos = 0;
        let mut data = std::mem::take(&mut self.carry);
        let read = self
            .source
            .chunk(&mut data)
            .map_err(|error| self.failed(&error))?;
        self.eof = read == 0;
        if !self.eof && codec.encoding == Encoding::Utf8 {
            self.carry = data.split_off(complete_utf8(&data));
        }
        let decoded = bytes::decode_with(&data, codec.encoding, codec.errors)?;
        let before = self.pending.len();
        self.push(&decoded, codec.newline);
        Ok(self.pending[before..].chars().count())
    }

    fn push(&mut self, text: &str, newline: Newline) {
        if newline != Newline::Translate {
            self.pending.push_str(text);
            return;
        }
        let had_text = !text.is_empty();
        let text = if self.after_cr {
            text.strip_prefix('\n').unwrap_or(text)
        } else {
            text
        };
        if had_text {
            self.after_cr = text.ends_with('\r');
        }
        if text.contains('\r') {
            self.pending
                .push_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
        } else {
            self.pending.push_str(text);
        }
    }

    fn take(&mut self, length: usize) -> String {
        let line = self.pending[self.pos..self.pos + length].to_string();
        self.pos += length;
        line
    }

    fn read_line(&mut self, codec: &Codec) -> Result<Option<String>> {
        let mut from = 0;
        loop {
            match line_end(&self.pending[self.pos..], from, codec.newline, self.eof) {
                Ok(end) => return Ok(Some(self.take(end))),
                Err(_) if self.eof => {
                    let rest = self.pending.len() - self.pos;
                    return Ok((rest > 0).then(|| self.take(rest)));
                }
                Err(resume) => from = resume,
            }
            self.fill(codec)?;
        }
    }

    fn read_text(&mut self, codec: &Codec, size: Option<usize>) -> Result<String> {
        let Some(wanted) = size else {
            while !self.eof {
                self.fill(codec)?;
            }
            return Ok(self.take(self.pending.len() - self.pos));
        };
        // Looks only at what is taken: programs read long files in small pieces.
        let mut end = self.pos;
        let mut left = wanted;
        loop {
            let mut rest = self.pending[end..].chars();
            while left > 0
                && let Some(char) = rest.next()
            {
                end += char.len_utf8();
                left -= 1;
            }
            let length = end - self.pos;
            if left == 0 || self.eof {
                return Ok(self.take(length));
            }
            self.fill(codec)?;
            end = self.pos + length;
        }
    }

    fn read_bytes(&mut self, size: Option<usize>) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let result = self.source.with_buffer(|reader| match size {
            Some(size) => (&mut *reader)
                .take(u64::try_from(size).unwrap_or(u64::MAX))
                .read_to_end(&mut out),
            None => reader.read_to_end(&mut out),
        });
        result.map_err(|error| self.failed(&error))?;
        Ok(out)
    }

    fn read_byte_line(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let result = self
            .source
            .with_buffer(|reader| reader.read_until(b'\n', &mut out));
        result.map_err(|error| self.failed(&error))?;
        Ok(out)
    }
}

// Writing ---------------------------------------------------------------------------------------

enum Sink {
    File(BufWriter<fs::File>),
    /// Goes through the output of the interpreter.
    Stdout,
    /// Written at once.
    Stderr,
}

impl Sink {
    fn write(&mut self, vm: &mut Vm, data: &[u8]) -> io::Result<()> {
        match self {
            Self::File(writer) => writer.write_all(data),
            Self::Stdout => {
                vm.output.write(&String::from_utf8_lossy(data));
                Ok(())
            }
            Self::Stderr => {
                vm.output.flush();
                io::stderr().lock().write_all(data)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::File(writer) => writer.flush(),
            Self::Stdout | Self::Stderr => Ok(()),
        }
    }
}

// The object ------------------------------------------------------------------------------------

enum State {
    Closed,
    Reader(Reader),
    Writer(Sink),
}

/// File object of a program.
pub struct File {
    name: String,
    mode: String,
    /// Text files only.
    codec: Option<Codec>,
    readable: bool,
    state: RefCell<State>,
}

impl std::fmt::Debug for File {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("File")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn make(name: &str, mode: &str, codec: Option<Codec>, state: State) -> Value {
    let file = Rc::new(File {
        name: name.to_string(),
        mode: mode.to_string(),
        codec,
        readable: matches!(state, State::Reader(_)),
        state: RefCell::new(state),
    });
    if matches!(&*file.state.borrow(), State::Writer(Sink::File(_))) {
        register(&file);
    }
    http::file_value(file)
}

fn standard(name: &str, mode: &str, state: State) -> Value {
    make(
        name,
        mode,
        Codec::new(Some("utf-8"), None, None).ok(),
        state,
    )
}

impl File {
    /// Type name.
    pub const fn kind(&self) -> BuiltinType {
        match (&self.codec, self.readable) {
            (Some(_), _) => BuiltinType::TextFile,
            (None, true) => BuiltinType::FileReader,
            (None, false) => BuiltinType::FileWriter,
        }
    }

    /// Text of `repr`.
    pub fn describe(&self, vm: &mut Vm) -> Result<String> {
        let (kind, name) = (
            self.kind().name(),
            vm.repr(&Value::str(self.name.as_str()))?,
        );
        Ok(match &self.codec {
            Some(codec) => format!(
                "<_io.{kind} name={name} mode='{}' encoding='{}'>",
                self.mode, codec.label
            ),
            None => format!("<_io.{kind} name={name}>"),
        })
    }

    /// Reads a field.
    pub fn field(&self, name: &str) -> Option<Value> {
        match name {
            "name" => Some(Value::str(self.name.as_str())),
            "mode" => Some(Value::str(self.mode.as_str())),
            "closed" => Some(Value::Bool(!self.is_open())),
            "encoding" => self
                .codec
                .as_ref()
                .map(|codec| Value::str(codec.label.as_str())),
            _ => None,
        }
    }

    fn is_open(&self) -> bool {
        !self
            .state
            .try_borrow()
            .is_ok_and(|state| matches!(*state, State::Closed))
    }

    /// Fails when the file is closed.
    pub fn ensure_open(&self) -> Result<()> {
        if self.is_open() {
            Ok(())
        } else {
            Err(value_error(CLOSED))
        }
    }

    /// Tells what the file can do. It does not ask the question of the other kind when closed.
    fn can(&self, writing: bool) -> Result<bool> {
        let able = self.readable != writing;
        if able && !self.is_open() {
            return Err(value_error(CLOSED.trim_end_matches('.')));
        }
        Ok(able)
    }

    /// Error for a file in the wrong state. Binary files give other messages than text files.
    fn refuse(
        &self,
        state: &State,
        capable: bool,
        closed: &str,
        (binary, text): (&str, &str),
    ) -> Box<Raise> {
        match (&self.codec, capable) {
            (Some(_), _) if matches!(state, State::Closed) => value_error(CLOSED),
            (Some(_), _) => raise("OSError", text),
            (None, true) => value_error(closed),
            (None, false) => raise("OSError", binary),
        }
    }

    fn with_reader<T>(
        &self,
        closed: &str,
        work: impl FnOnce(&mut Reader, Option<&Codec>) -> Result<T>,
    ) -> Result<T> {
        match &mut *self.state.borrow_mut() {
            State::Reader(reader) => work(reader, self.codec.as_ref()),
            other => Err(self.refuse(other, self.readable, closed, ("read", "not readable"))),
        }
    }

    fn with_writer<T>(&self, closed: &str, work: impl FnOnce(&mut Sink) -> Result<T>) -> Result<T> {
        match &mut *self.state.borrow_mut() {
            State::Writer(sink) => work(sink),
            other => Err(self.refuse(other, !self.readable, closed, ("write", "not writable"))),
        }
    }

    /// Reads the next line, or nothing at the end of the file.
    fn line(&self, closed: &str) -> Result<Option<Value>> {
        self.with_reader(closed, |reader, codec| {
            if let Some(codec) = codec {
                return Ok(reader.read_line(codec)?.map(Value::str));
            }
            let line = reader.read_byte_line()?;
            Ok((!line.is_empty()).then(|| bytes::value(line)))
        })
    }

    /// Implements `__next__`.
    pub fn next_line(&self) -> Result<Option<Value>> {
        self.line("readline of closed file")
    }

    fn readline(&self) -> Result {
        Ok(self
            .line("readline of closed file")?
            .unwrap_or_else(|| self.empty()))
    }

    fn empty(&self) -> Value {
        if self.codec.is_some() {
            Value::str("")
        } else {
            bytes::value(Vec::new())
        }
    }

    fn readlines(&self) -> Result {
        let mut lines = Vec::new();
        while let Some(line) = self.line(CLOSED)? {
            lines.push(line);
        }
        Ok(Value::list(lines))
    }

    fn read(&self, size: Option<usize>) -> Result {
        self.with_reader("read of closed file", |reader, codec| match codec {
            Some(codec) => reader.read_text(codec, size).map(Value::str),
            None => reader.read_bytes(size).map(bytes::value),
        })
    }

    fn write(&self, vm: &mut Vm, data: &Value) -> Result {
        match (data, &self.codec) {
            (Value::Str(data), Some(_)) => {
                self.write_text(vm, data)?;
                Ok(Value::len(data.chars().count()))
            }
            (Value::Bytes(data), None) => {
                self.write_bytes(vm, data)?;
                Ok(Value::len(data.len()))
            }
            (other, Some(_)) => self.wrong_data(format!(
                "write() argument must be str, not {}",
                other.type_name()
            )),
            (other, None) => self.wrong_data(format!(
                "a bytes-like object is required, not '{}'",
                other.type_name()
            )),
        }
    }

    /// Fails with the type error, unless the file is closed or cannot be written at all.
    fn wrong_data(&self, message: String) -> Result {
        self.with_writer("write to closed file", |_| Err(type_error(message)))
    }

    /// Writes text of a text file.
    pub fn write_text(&self, vm: &mut Vm, text: &str) -> Result<()> {
        let Some(codec) = &self.codec else {
            return self
                .wrong_data("a bytes-like object is required, not 'str'".to_string())
                .map(|_| ());
        };
        let translated = codec.newline.for_writing(text);
        let data = bytes::encode_with(&translated, codec.encoding, codec.errors)?;
        self.write_bytes(vm, &data)
    }

    fn write_bytes(&self, vm: &mut Vm, data: &[u8]) -> Result<()> {
        self.with_writer("write to closed file", |sink| {
            sink.write(vm, data)
                .map_err(|error| io_error(&self.name, &error))
        })
    }

    /// Writes the buffer without needing the interpreter.
    fn flush_buffer(&self) -> Result<()> {
        match self.state.try_borrow_mut().as_deref_mut() {
            Ok(State::Writer(sink)) => sink.flush().map_err(|error| io_error(&self.name, &error)),
            _ => Ok(()),
        }
    }

    /// Implements `flush`.
    pub fn flush(&self, vm: &mut Vm) -> Result<()> {
        match &mut *self.state.borrow_mut() {
            State::Writer(sink) => sink.flush().map_err(|error| io_error(&self.name, &error))?,
            State::Reader(_) => {}
            State::Closed => {
                let binary_writer = self.codec.is_none() && !self.readable;
                return Err(value_error(if binary_writer {
                    "flush of closed file"
                } else {
                    CLOSED
                }));
            }
        }
        vm.output.flush();
        Ok(())
    }

    /// Writes the data and closes the file. Closing twice is fine.
    pub fn close(&self, vm: &mut Vm) -> Result<()> {
        let state = std::mem::replace(&mut *self.state.borrow_mut(), State::Closed);
        if let State::Writer(mut sink) = state {
            sink.flush().map_err(|error| io_error(&self.name, &error))?;
            vm.output.flush();
        }
        Ok(())
    }
}
