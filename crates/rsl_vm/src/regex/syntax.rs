//! Translation of Python pattern syntax into the syntax of `fancy-regex`.
//!
//! The text is parsed once, with the rules and the error messages of Python, and written again in
//! a form that the crate reads in only one way. Groups stay unnamed, because the crate forbids
//! numbered references when it sees a name.

use std::fmt::Write as _;

pub const IGNORECASE: i64 = 2;
pub const LOCALE: i64 = 4;
pub const MULTILINE: i64 = 8;
pub const DOTALL: i64 = 16;
pub const UNICODE: i64 = 32;
pub const VERBOSE: i64 = 64;
pub const DEBUG: i64 = 128;
pub const ASCII: i64 = 256;

/// Largest repeat count plus one, as in Python.
const MAX_REPEAT: u64 = u32::MAX as u64;

/// Groups inside groups. The crate reads up to 64 of them, and the translation adds its own.
const MAX_DEPTH: usize = 60;

/// Why a pattern was refused.
#[derive(Debug)]
pub struct SyntaxError {
    /// Text without the position.
    pub message: String,
    /// Position in characters.
    pub position: Option<usize>,
    /// The error is an `OverflowError` and not a pattern error.
    pub overflow: bool,
}

impl SyntaxError {
    /// Message in the form of Python.
    pub fn text(&self) -> String {
        match self.position {
            Some(position) => format!("{} at position {position}", self.message),
            None => self.message.clone(),
        }
    }
}

type Result<T> = std::result::Result<T, SyntaxError>;

/// A pattern in the syntax of the crate, with what the module needs to know about it.
#[derive(Debug)]
pub struct Translated {
    pub regex: String,
    pub flags: i64,
    pub groups: usize,
    /// Names with their numbers, in the order of definition.
    pub names: Vec<(String, usize)>,
    /// Enclosing group of every group, where index zero stands for none.
    pub parents: Vec<usize>,
}

// The flags are independent switches of one pattern, so a state machine would only hide them.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
struct Mode {
    ignore: bool,
    multiline: bool,
    dotall: bool,
    verbose: bool,
    ascii: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Atom,
    /// `^`, `$`, `\b`, and the like: nothing to repeat.
    Anchor,
    Repeat,
}

struct Item {
    text: String,
    lo: u64,
    /// Longest width, or none when it has no limit.
    hi: Option<u64>,
    kind: Kind,
}

impl Item {
    const fn atom(text: String) -> Self {
        Self {
            text,
            lo: 1,
            hi: Some(1),
            kind: Kind::Atom,
        }
    }

    fn anchor(text: &str) -> Self {
        Self {
            text: text.to_string(),
            lo: 0,
            hi: Some(0),
            kind: Kind::Anchor,
        }
    }
}

/// Text with the widths of what it matches.
struct Seq {
    text: String,
    lo: u64,
    hi: Option<u64>,
}

struct Group {
    name: Option<String>,
    parent: usize,
    lo: u64,
    hi: Option<u64>,
    open: bool,
}

/// Escape that stands for one thing.
enum Esc {
    Char(char),
    /// One of `dDsSwW`.
    Category(char),
    Anchor(char),
    Backref(usize),
}

struct Parser {
    src: Vec<char>,
    i: usize,
    mode: Mode,
    flags: i64,
    /// Group zero stands for the whole pattern.
    groups: Vec<Group>,
    open: Vec<usize>,
    /// Groups of any kind around the place that is read.
    depth: usize,
    /// References from conditions, checked when the whole pattern is known.
    condition_refs: Vec<(usize, usize)>,
    variable_look_behind: bool,
}

/// Translates a pattern. The flags are those of the caller, as numbers.
pub fn translate(pattern: &str, flags: i64) -> Result<Translated> {
    let mut parser = Parser {
        src: pattern.chars().collect(),
        i: 0,
        mode: Mode {
            ignore: flags & IGNORECASE != 0,
            multiline: flags & MULTILINE != 0,
            dotall: flags & DOTALL != 0,
            verbose: flags & VERBOSE != 0,
            ascii: flags & ASCII != 0,
        },
        flags,
        groups: vec![Group {
            name: None,
            parent: 0,
            lo: 0,
            hi: None,
            open: false,
        }],
        open: Vec::new(),
        depth: 0,
        condition_refs: Vec::new(),
        variable_look_behind: false,
    };
    let body = parser.alternation(true)?;
    if parser.i < parser.src.len() {
        return Err(parser.error("unbalanced parenthesis", 0));
    }
    let count = parser.groups.len();
    if let Some(&(group, position)) = parser.condition_refs.iter().find(|(g, _)| *g >= count) {
        return Err(SyntaxError {
            message: format!("invalid group reference {group}"),
            position: Some(position),
            overflow: false,
        });
    }
    if parser.variable_look_behind {
        return Err(plain("look-behind requires fixed-width pattern"));
    }
    let names = parser
        .groups
        .iter()
        .enumerate()
        .filter_map(|(number, group)| group.name.clone().map(|name| (name, number)))
        .collect();
    let mut flags = parser.flags;
    if flags & ASCII == 0 {
        flags |= UNICODE;
    }
    Ok(Translated {
        regex: format!("(?:{})", body.text),
        flags,
        groups: count - 1,
        names,
        parents: parser.groups.iter().map(|group| group.parent).collect(),
    })
}

fn plain(message: &str) -> SyntaxError {
    SyntaxError {
        message: message.to_string(),
        position: None,
        overflow: false,
    }
}

/// Writes a character so that the crate reads it as that character anywhere.
fn literal_text(c: char) -> String {
    if c.is_ascii_alphanumeric() {
        c.to_string()
    } else {
        format!("\\x{{{:X}}}", u32::from(c))
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

const fn add(a: u64, b: u64) -> u64 {
    a.saturating_add(b)
}

fn add_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a.zip(b).map(|(a, b)| add(a, b))
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.src.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.i += 1;
        }
        found
    }

    /// Error that points `offset` characters before the next unread one.
    fn error(&self, message: &str, offset: usize) -> SyntaxError {
        SyntaxError {
            message: message.to_string(),
            position: Some(self.i.saturating_sub(offset)),
            overflow: false,
        }
    }

    /// Reads up to `count` characters that satisfy the test.
    fn take_while(&mut self, count: usize, test: impl Fn(char) -> bool) -> String {
        let mut out = String::new();
        while out.chars().count() < count
            && let Some(c) = self.peek()
            && test(c)
        {
            out.push(c);
            self.i += 1;
        }
        out
    }

    /// Reads a name up to the terminator, as `getuntil` of Python.
    fn name_until(&mut self, end: char, what: &str) -> Result<String> {
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                if out.is_empty() {
                    return Err(self.error(&format!("missing {what}"), 0));
                }
                let length = out.chars().count();
                return Err(self.error(&format!("missing {end}, unterminated name"), length));
            };
            self.i += 1;
            if c == end {
                if out.is_empty() {
                    return Err(self.error(&format!("missing {what}"), 1));
                }
                return Ok(out);
            }
            out.push(c);
        }
    }

    // Structure ------------------------------------------------------------------------------

    fn alternation(&mut self, first: bool) -> Result<Seq> {
        let mut branches = Vec::new();
        loop {
            branches.push(self.sequence(first && branches.is_empty())?);
            if !self.eat('|') {
                break;
            }
        }
        let lo = branches.iter().map(|b| b.lo).min().unwrap_or(0);
        let hi = branches
            .iter()
            .try_fold(0, |most, b| b.hi.map(|hi| hi.max(most)));
        let texts: Vec<&str> = branches.iter().map(|b| b.text.as_str()).collect();
        Ok(Seq {
            text: texts.join("|"),
            lo,
            hi,
        })
    }

    fn sequence(&mut self, first: bool) -> Result<Seq> {
        let mut items: Vec<Item> = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            self.i += 1;
            if self.mode.verbose {
                if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c') {
                    continue;
                }
                if c == '#' {
                    while let Some(next) = self.peek() {
                        self.i += 1;
                        if next == '\n' {
                            break;
                        }
                    }
                    continue;
                }
            }
            match c {
                '\\' => items.push(self.escape_item()?),
                '[' => items.push(self.class()?),
                '*' | '+' | '?' | '{' => self.repeat(c, &mut items)?,
                '.' => items.push(Item::atom(
                    if self.mode.dotall { "(?s:.)" } else { "." }.to_string(),
                )),
                '(' => {
                    if let Some(item) = self.group(first && items.is_empty())? {
                        items.push(item);
                    }
                }
                '^' => items.push(Item::anchor(if self.mode.multiline {
                    "(?m:^)"
                } else {
                    "\\A"
                })),
                '$' => items.push(Item::anchor(if self.mode.multiline {
                    "(?m:$)"
                } else {
                    "(?=\\n?\\z)"
                })),
                _ => items.push(self.char_item(c)),
            }
        }
        let mut seq = Seq {
            text: String::new(),
            lo: 0,
            hi: Some(0),
        };
        for item in items {
            seq.text.push_str(&item.text);
            seq.lo = add(seq.lo, item.lo);
            seq.hi = add_opt(seq.hi, item.hi);
        }
        Ok(seq)
    }

    fn char_item(&self, c: char) -> Item {
        let text = literal_text(c);
        if !self.mode.ignore {
            return Item::atom(text);
        }
        if self.mode.ascii {
            // Only the ASCII letters have another case here.
            return Item::atom(if c.is_ascii_alphabetic() {
                format!("[{}]", fold_pieces(c, c, true))
            } else {
                text
            });
        }
        Item::atom(if c.is_alphabetic() {
            format!("(?i:{text})")
        } else {
            text
        })
    }

    // Repeats --------------------------------------------------------------------------------

    fn repeat(&mut self, c: char, items: &mut Vec<Item>) -> Result<()> {
        let here = self.i;
        let (min, max) = match c {
            '?' => (0, Some(1)),
            '*' => (0, None),
            '+' => (1, None),
            _ => {
                let Some(bounds) = self.braces()? else {
                    items.push(self.char_item('{'));
                    return Ok(());
                };
                bounds
            }
        };
        let Some(last) = items.last_mut() else {
            return Err(self.error("nothing to repeat", self.i - here + 1));
        };
        match last.kind {
            Kind::Anchor => return Err(self.error("nothing to repeat", self.i - here + 1)),
            Kind::Repeat => return Err(self.error("multiple repeat", self.i - here + 1)),
            Kind::Atom => {}
        }
        let lazy = self.eat('?');
        let possessive = !lazy && self.eat('+');
        let body = std::mem::take(&mut last.text);
        let (lo, hi) = (last.lo, last.hi);
        let text = if hi == Some(0) {
            // Repeating a zero-width test either keeps it or makes it optional.
            if min == 0 {
                // The crate refuses to repeat a test, so the choice is written out.
                if lazy {
                    format!("(?:|{body})")
                } else {
                    format!("(?:{body}|)")
                }
            } else {
                body
            }
        } else {
            let mut text = body;
            text.push_str(&quantifier(min, max));
            if lazy {
                text.push('?');
            }
            if possessive {
                text = format!("(?>{text})");
            }
            text
        };
        last.text = text;
        last.lo = lo.saturating_mul(min);
        last.hi = match (hi, max) {
            (Some(0), _) => Some(0),
            (Some(hi), Some(max)) => Some(hi.saturating_mul(max)),
            _ => None,
        };
        last.kind = Kind::Repeat;
        Ok(())
    }

    /// Reads `m,n}` after a brace. Returns none when it is a literal brace.
    fn braces(&mut self) -> Result<Option<(u64, Option<u64>)>> {
        let here = self.i;
        if self.peek() == Some('}') {
            return Ok(None);
        }
        let low = self.take_while(usize::MAX, |c| c.is_ascii_digit());
        let high = if self.eat(',') {
            self.take_while(usize::MAX, |c| c.is_ascii_digit())
        } else {
            low.clone()
        };
        if !self.eat('}') {
            self.i = here;
            return Ok(None);
        }
        let number = |text: &str, error: &Self| -> Result<Option<u64>> {
            if text.is_empty() {
                return Ok(None);
            }
            match text.parse::<u64>() {
                Ok(value) if value < MAX_REPEAT => Ok(Some(value)),
                _ => Err(SyntaxError {
                    overflow: true,
                    position: None,
                    ..error.error("the repetition number is too large", 0)
                }),
            }
        };
        let min = number(&low, self)?.unwrap_or(0);
        let max = number(&high, self)?;
        if max.is_some_and(|max| max < min) {
            return Err(self.error("min repeat greater than max repeat", self.i - here));
        }
        Ok(Some((min, max)))
    }

    // Escapes --------------------------------------------------------------------------------

    /// Reads the character after a backslash.
    fn after_backslash(&mut self) -> Result<char> {
        match self.peek() {
            Some(c) => {
                self.i += 1;
                Ok(c)
            }
            None => Err(SyntaxError {
                message: "bad escape (end of pattern)".to_string(),
                position: Some(self.src.len() - 1),
                overflow: false,
            }),
        }
    }

    fn escape_item(&mut self) -> Result<Item> {
        match self.escape(false)? {
            Esc::Char(c) => Ok(self.char_item(c)),
            Esc::Category(c) => Ok(self.wrap_case(Item::atom(category_text(c, self.mode.ascii)))),
            Esc::Anchor(c) => Ok(Item::anchor(&anchor_text(c, self.mode.ascii))),
            Esc::Backref(group) => {
                let width = &self.groups[group];
                let text = format!("(?:\\{group})");
                let mut item = Item::atom(if self.mode.ignore {
                    format!("(?i:{text})")
                } else {
                    text
                });
                item.lo = width.lo;
                item.hi = width.hi;
                Ok(item)
            }
        }
    }

    fn wrap_case(&self, mut item: Item) -> Item {
        // With the ASCII flag the letters of the categories have no other case.
        if self.mode.ignore && !self.mode.ascii {
            item.text = format!("(?i:{})", item.text);
        }
        item
    }

    /// Reads an escape. The backslash is read already.
    fn escape(&mut self, in_class: bool) -> Result<Esc> {
        let start = self.i - 1;
        let c = self.after_backslash()?;
        let simple = match c {
            'a' => Some('\x07'),
            'b' if in_class => Some('\x08'),
            'f' => Some('\x0c'),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'v' => Some('\x0b'),
            '\\' => Some('\\'),
            _ => None,
        };
        if let Some(c) = simple {
            return Ok(Esc::Char(c));
        }
        match c {
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => return Ok(Esc::Category(c)),
            'A' | 'Z' | 'b' | 'B' if !in_class => return Ok(Esc::Anchor(c)),
            'x' | 'u' | 'U' => return self.hex_escape(c, start),
            '0' => return self.octal(c, start),
            '1'..='7' if in_class => return self.octal(c, start),
            '1'..='9' if !in_class => return self.group_reference(c, start),
            _ => {}
        }
        if c.is_ascii_alphanumeric() {
            let text: String = self.src[start..self.i].iter().collect();
            return Err(self.error(&format!("bad escape {text}"), 2));
        }
        Ok(Esc::Char(c))
    }

    fn hex_escape(&mut self, kind: char, start: usize) -> Result<Esc> {
        let length = match kind {
            'x' => 2,
            'u' => 4,
            _ => 8,
        };
        let digits = self.take_while(length, |c| c.is_ascii_hexdigit());
        let text: String = self.src[start..self.i].iter().collect();
        if digits.len() != length {
            return Err(self.error(&format!("incomplete escape {text}"), self.i - start));
        }
        let value = u32::from_str_radix(&digits, 16).unwrap_or(u32::MAX);
        char::from_u32(value)
            .map(Esc::Char)
            .ok_or_else(|| self.error(&format!("bad escape {text}"), self.i - start))
    }

    fn octal(&mut self, first: char, start: usize) -> Result<Esc> {
        let mut digits = first.to_string();
        digits.push_str(&self.take_while(2, |c| ('0'..='7').contains(&c)));
        self.octal_value(&digits, start)
    }

    fn octal_value(&self, digits: &str, start: usize) -> Result<Esc> {
        let value = u32::from_str_radix(digits, 8).unwrap_or(0);
        match char::from_u32(value).filter(|_| value <= 0o377) {
            Some(c) => Ok(Esc::Char(c)),
            None => Err(self.error(
                &format!("octal escape value \\{digits} outside of range 0-0o377"),
                self.i - start,
            )),
        }
    }

    /// A digit after a backslash is a reference to a group or an octal number.
    fn group_reference(&mut self, first: char, start: usize) -> Result<Esc> {
        let mut digits = first.to_string();
        if let Some(second) = self.peek().filter(char::is_ascii_digit) {
            self.i += 1;
            digits.push(second);
            let octal = |c: char| ('0'..='7').contains(&c);
            if octal(first)
                && octal(second)
                && let Some(third) = self.peek().filter(|c| octal(*c))
            {
                self.i += 1;
                digits.push(third);
                return self.octal_value(&digits, start);
            }
        }
        let group: usize = digits.parse().unwrap_or(usize::MAX);
        if group >= self.groups.len() {
            return Err(self.error(&format!("invalid group reference {group}"), digits.len()));
        }
        if self.groups[group].open {
            return Err(self.error("cannot refer to an open group", digits.len() + 1));
        }
        Ok(Esc::Backref(group))
    }

    // Classes --------------------------------------------------------------------------------

    fn class(&mut self) -> Result<Item> {
        let here = self.i - 1;
        let negated = self.eat('^');
        let ascii_fold = self.mode.ignore && self.mode.ascii;
        let mut text = String::from(if negated { "[^" } else { "[" });
        let mut count = 0;
        loop {
            let Some(this) = self.peek() else {
                return Err(self.error("unterminated character set", self.i - here));
            };
            let this_start = self.i;
            self.i += 1;
            if this == ']' && count > 0 {
                break;
            }
            count += 1;
            let first = self.class_atom(this)?;
            let first_end = self.i;
            if !self.eat('-') {
                text.push_str(&first.text());
                if let (ClassAtom::Char(c), true) = (&first, ascii_fold) {
                    text.push_str(&fold_pieces(*c, *c, false));
                }
                continue;
            }
            let Some(that) = self.peek() else {
                return Err(self.error("unterminated character set", self.i - here));
            };
            let that_start = self.i;
            self.i += 1;
            if that == ']' {
                text.push_str(&first.text());
                if let (ClassAtom::Char(c), true) = (&first, ascii_fold) {
                    text.push_str(&fold_pieces(*c, *c, false));
                }
                text.push_str("\\x{2D}");
                break;
            }
            let second = self.class_atom(that)?;
            let range = match (&first, &second) {
                (ClassAtom::Char(lo), ClassAtom::Char(hi)) if lo <= hi => (*lo, *hi),
                _ => {
                    let raw =
                        |from: usize, to: usize| -> String { self.src[from..to].iter().collect() };
                    let message = format!(
                        "bad character range {}-{}",
                        raw(this_start, first_end),
                        raw(that_start, self.i)
                    );
                    return Err(self.error(&message, self.i - this_start));
                }
            };
            let _ = write!(
                text,
                "{}-{}",
                literal_class(range.0),
                literal_class(range.1)
            );
            if ascii_fold {
                text.push_str(&fold_pieces(range.0, range.1, false));
            }
        }
        text.push(']');
        let mut item = Item::atom(text);
        if self.mode.ignore && !ascii_fold {
            item.text = format!("(?i:{})", item.text);
        }
        Ok(item)
    }

    /// Reads one member of a class whose first character is read.
    fn class_atom(&mut self, c: char) -> Result<ClassAtom> {
        if c != '\\' {
            return Ok(ClassAtom::Char(c));
        }
        match self.escape(true)? {
            Esc::Char(c) => Ok(ClassAtom::Char(c)),
            Esc::Category(c) => Ok(ClassAtom::Category(class_category(c, self.mode.ascii))),
            Esc::Anchor(_) | Esc::Backref(_) => Err(self.error("bad escape", 0)),
        }
    }

    // Groups ---------------------------------------------------------------------------------

    fn group(&mut self, first: bool) -> Result<Option<Item>> {
        if self.depth == MAX_DEPTH {
            return Err(self.error("too many nested groups", 1));
        }
        self.depth += 1;
        let item = self.group_body(first);
        self.depth -= 1;
        item
    }

    fn group_body(&mut self, first: bool) -> Result<Option<Item>> {
        let start = self.i - 1;
        let mut capture = true;
        let mut name = None;
        let mut prefix = "";
        let mut scoped = None;
        if self.eat('?') {
            let Some(c) = self.peek() else {
                return Err(self.error("unexpected end of pattern", 0));
            };
            self.i += 1;
            match c {
                'P' => {
                    if self.eat('<') {
                        name = Some(self.group_name('>')?);
                    } else if self.eat('=') {
                        return self.named_reference().map(Some);
                    } else {
                        let Some(next) = self.peek() else {
                            return Err(self.error("unexpected end of pattern", 0));
                        };
                        self.i += 1;
                        return Err(self.error(&format!("unknown extension ?P{next}"), 3));
                    }
                }
                ':' => capture = false,
                '>' => {
                    capture = false;
                    prefix = "?>";
                }
                '#' => return self.comment(start),
                '=' | '!' => return self.look(start, c, false).map(Some),
                '<' => {
                    let Some(next) = self.peek() else {
                        return Err(self.error("unexpected end of pattern", 0));
                    };
                    self.i += 1;
                    if next != '=' && next != '!' {
                        return Err(self.error(&format!("unknown extension ?<{next}"), 3));
                    }
                    return self.look(start, next, true).map(Some);
                }
                '(' => return self.conditional(start).map(Some),
                c if "iLmsxau-".contains(c) => {
                    let Some(flags) = self.inline_flags(c)? else {
                        // Global flags.
                        if !first {
                            return Err(self.error(
                                "global flags not at the start of the expression",
                                self.i - start,
                            ));
                        }
                        return Ok(None);
                    };
                    capture = false;
                    scoped = Some(flags);
                }
                c => return Err(self.error(&format!("unknown extension ?{c}"), 2)),
            }
        }
        let saved = self.mode;
        if let Some((on, off)) = scoped {
            self.apply_flags(on, off);
        }
        let group = if capture {
            Some(self.open_group(name)?)
        } else {
            None
        };
        let body = self.alternation(false);
        self.mode = saved;
        let body = body?;
        if !self.eat(')') {
            return Err(self.error("missing ), unterminated subpattern", self.i - start));
        }
        let text = match group {
            Some(_) => format!("({})", body.text),
            None if prefix.is_empty() => format!("(?:{})", body.text),
            None => format!("({prefix}{})", body.text),
        };
        if let Some(number) = group {
            self.close_group(number, &body);
        }
        Ok(Some(Item {
            text,
            lo: body.lo,
            hi: body.hi,
            kind: Kind::Atom,
        }))
    }

    fn group_name(&mut self, end: char) -> Result<String> {
        let name = self.name_until(end, "group name")?;
        if is_identifier(&name) {
            Ok(name)
        } else {
            let length = name.chars().count() + 1;
            Err(self.error(
                &format!(
                    "bad character in group name {}",
                    crate::format::str_repr(&name)
                ),
                length,
            ))
        }
    }

    fn open_group(&mut self, name: Option<String>) -> Result<usize> {
        let number = self.groups.len();
        if let Some(name) = &name
            && let Some(old) = self
                .groups
                .iter()
                .position(|group| group.name.as_deref() == Some(name))
        {
            let message = format!(
                "redefinition of group name {} as group {number}; was group {old}",
                crate::format::str_repr(name)
            );
            return Err(self.error(&message, name.chars().count() + 1));
        }
        self.groups.push(Group {
            name,
            parent: self.open.last().copied().unwrap_or(0),
            lo: 0,
            hi: None,
            open: true,
        });
        self.open.push(number);
        Ok(number)
    }

    fn close_group(&mut self, number: usize, body: &Seq) {
        self.open.pop();
        let group = &mut self.groups[number];
        group.open = false;
        group.lo = body.lo;
        group.hi = body.hi;
    }

    fn named_reference(&mut self) -> Result<Item> {
        let name = self.group_name(')')?;
        let length = name.chars().count() + 1;
        let Some(number) = self
            .groups
            .iter()
            .position(|group| group.name.as_deref() == Some(&name))
        else {
            let message = format!("unknown group name {}", crate::format::str_repr(&name));
            return Err(self.error(&message, length));
        };
        if self.groups[number].open {
            return Err(self.error("cannot refer to an open group", length));
        }
        let text = format!("(?:\\{number})");
        let mut item = Item::atom(if self.mode.ignore {
            format!("(?i:{text})")
        } else {
            text
        });
        item.lo = self.groups[number].lo;
        item.hi = self.groups[number].hi;
        Ok(item)
    }

    fn comment(&mut self, start: usize) -> Result<Option<Item>> {
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error("missing ), unterminated comment", self.i - start));
            };
            self.i += 1;
            if c == ')' {
                return Ok(None);
            }
        }
    }

    fn look(&mut self, start: usize, kind: char, behind: bool) -> Result<Item> {
        let body = self.alternation(false)?;
        if !self.eat(')') {
            return Err(self.error("missing ), unterminated subpattern", self.i - start));
        }
        if behind && body.hi != Some(body.lo) {
            self.variable_look_behind = true;
        }
        let text = format!("(?{}{kind}{})", if behind { "<" } else { "" }, body.text);
        Ok(Item {
            text,
            lo: 0,
            hi: Some(0),
            kind: Kind::Atom,
        })
    }

    fn conditional(&mut self, start: usize) -> Result<Item> {
        let name = self.name_until(')', "group name")?;
        let length = name.chars().count() + 1;
        let number = if is_identifier(&name) {
            let found = self
                .groups
                .iter()
                .position(|group| group.name.as_deref() == Some(&name));
            found.ok_or_else(|| {
                let message = format!("unknown group name {}", crate::format::str_repr(&name));
                self.error(&message, length)
            })?
        } else if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
            let number: usize = name.parse().unwrap_or(usize::MAX);
            if number == 0 {
                return Err(self.error("bad group number", length));
            }
            number
        } else {
            let message = format!(
                "bad character in group name {}",
                crate::format::str_repr(&name)
            );
            return Err(self.error(&message, length));
        };
        self.condition_refs.push((number, self.i - length));
        let yes = self.sequence(false)?;
        let no = self.eat('|').then(|| self.sequence(false)).transpose()?;
        if self.peek() == Some('|') {
            return Err(self.error("conditional backref with more than two branches", 0));
        }
        if !self.eat(')') {
            return Err(self.error("missing ), unterminated subpattern", self.i - start));
        }
        let mut text = format!("(?({number}){}", yes.text);
        let (lo, hi) = match &no {
            Some(no) => {
                text.push('|');
                text.push_str(&no.text);
                (yes.lo.min(no.lo), yes.hi.zip(no.hi).map(|(a, b)| a.max(b)))
            }
            None => (0, yes.hi),
        };
        text.push(')');
        Ok(Item {
            text,
            lo,
            hi,
            kind: Kind::Atom,
        })
    }

    /// Reads flags after `(?`. Returns none when they apply to the whole pattern.
    fn inline_flags(&mut self, first: char) -> Result<Option<(i64, i64)>> {
        let flag = |c: char| match c {
            'i' => Some(IGNORECASE),
            'L' => Some(LOCALE),
            'm' => Some(MULTILINE),
            's' => Some(DOTALL),
            'x' => Some(VERBOSE),
            'a' => Some(ASCII),
            'u' => Some(UNICODE),
            _ => None,
        };
        let types = LOCALE | ASCII | UNICODE;
        let mut on = 0;
        let mut off = 0;
        let mut c = first;
        if c != '-' {
            loop {
                let Some(value) = flag(c) else {
                    return Err(self.error("unknown flag", 1));
                };
                if c == 'L' {
                    return Err(self.error(
                        "bad inline flags: cannot use 'L' flag with a str pattern",
                        0,
                    ));
                }
                on |= value;
                if value & types != 0 && on & types != value {
                    return Err(self.error(
                        "bad inline flags: flags 'a', 'u' and 'L' are incompatible",
                        0,
                    ));
                }
                let Some(next) = self.peek() else {
                    return Err(self.error("missing -, : or )", 0));
                };
                self.i += 1;
                c = next;
                if matches!(c, ')' | '-' | ':') {
                    break;
                }
                if flag(c).is_none() {
                    let message = if c.is_alphabetic() {
                        "unknown flag"
                    } else {
                        "missing -, : or )"
                    };
                    return Err(self.error(message, 1));
                }
            }
        }
        if c == ')' {
            self.flags |= on;
            self.apply_flags(on, 0);
            return Ok(None);
        }
        if c == '-' {
            let Some(next) = self.peek() else {
                return Err(self.error("missing flag", 0));
            };
            self.i += 1;
            c = next;
            if flag(c).is_none() {
                let message = if c.is_alphabetic() {
                    "unknown flag"
                } else {
                    "missing flag"
                };
                return Err(self.error(message, 1));
            }
            loop {
                let value = flag(c).unwrap_or(0);
                if value & types != 0 {
                    return Err(self.error(
                        "bad inline flags: cannot turn off flags 'a', 'u' and 'L'",
                        0,
                    ));
                }
                off |= value;
                let Some(next) = self.peek() else {
                    return Err(self.error("missing :", 0));
                };
                self.i += 1;
                c = next;
                if c == ':' {
                    break;
                }
                if flag(c).is_none() {
                    let message = if c.is_alphabetic() {
                        "unknown flag"
                    } else {
                        "missing :"
                    };
                    return Err(self.error(message, 1));
                }
            }
        }
        if on & off != 0 {
            return Err(self.error("bad inline flags: flag turned on and off", 1));
        }
        Ok(Some((on, off)))
    }

    fn apply_flags(&mut self, on: i64, off: i64) {
        let set = |old: bool, flag: i64| (old || on & flag != 0) && off & flag == 0;
        self.mode.ignore = set(self.mode.ignore, IGNORECASE);
        self.mode.multiline = set(self.mode.multiline, MULTILINE);
        self.mode.dotall = set(self.mode.dotall, DOTALL);
        self.mode.verbose = set(self.mode.verbose, VERBOSE);
        if on & ASCII != 0 {
            self.mode.ascii = true;
        }
        if on & UNICODE != 0 {
            self.mode.ascii = false;
        }
    }
}

/// Member of a class.
enum ClassAtom {
    Char(char),
    /// Text that stands for a set of characters.
    Category(String),
}

impl ClassAtom {
    fn text(&self) -> String {
        match self {
            Self::Char(c) => literal_class(*c),
            Self::Category(text) => text.clone(),
        }
    }
}

/// Class members for the other case of the ASCII letters between two characters, and with
/// `with_self` the characters themselves.
fn fold_pieces(lo: char, hi: char, with_self: bool) -> String {
    let mut out = String::new();
    if with_self {
        out.push_str(&literal_class(lo));
        if lo != hi {
            let _ = write!(out, "-{}", literal_class(hi));
        }
    }
    for (from, to, shift) in [('a', 'z', -32_i32), ('A', 'Z', 32)] {
        let low = lo.max(from);
        let high = hi.min(to);
        if low <= high {
            let moved = |c: char| u32::try_from(i32::try_from(u32::from(c)).unwrap_or(0) + shift);
            if let (Ok(a), Ok(b)) = (moved(low), moved(high)) {
                let _ = write!(out, "\\x{{{a:X}}}-\\x{{{b:X}}}");
            }
        }
    }
    out
}

fn literal_class(c: char) -> String {
    format!("\\x{{{:X}}}", u32::from(c))
}

fn quantifier(min: u64, max: Option<u64>) -> String {
    match (min, max) {
        (0, None) => "*".to_string(),
        (1, None) => "+".to_string(),
        (0, Some(1)) => "?".to_string(),
        (min, None) => format!("{{{min},}}"),
        (min, Some(max)) if min == max => format!("{{{min}}}"),
        (min, Some(max)) => format!("{{{min},{max}}}"),
    }
}

const WORD: &str = "\\p{L}\\p{N}_";
const SPACE: &str = "\\s\\x{1C}-\\x{1F}";
const ASCII_WORD: &str = "0-9A-Za-z_";
const ASCII_SPACE: &str = "\\x{20}\\x{9}-\\x{D}";

/// Members of a class that stand for `\d` and its relatives.
fn class_category(c: char, ascii: bool) -> String {
    match (c, ascii) {
        ('d', false) => "\\d".to_string(),
        ('D', false) => "\\D".to_string(),
        ('d', true) => "0-9".to_string(),
        ('D', true) => "[^0-9]".to_string(),
        ('w', false) => WORD.to_string(),
        ('W', false) => format!("[^{WORD}]"),
        ('w', true) => ASCII_WORD.to_string(),
        ('W', true) => format!("[^{ASCII_WORD}]"),
        ('s', false) => SPACE.to_string(),
        ('S', false) => format!("[^{SPACE}]"),
        ('s', true) => ASCII_SPACE.to_string(),
        (_, _) => format!("[^{ASCII_SPACE}]"),
    }
}

/// Text for `\d` and its relatives outside a class.
fn category_text(c: char, ascii: bool) -> String {
    let inner = class_category(c, ascii);
    if inner.starts_with('[') || inner == "\\d" || inner == "\\D" {
        inner
    } else {
        format!("[{inner}]")
    }
}

fn anchor_text(c: char, ascii: bool) -> String {
    match (c, ascii) {
        ('A', _) => "\\A".to_string(),
        ('Z', _) => "\\z".to_string(),
        ('b', false) => "\\b".to_string(),
        ('B', false) => "(?:(?!\\A\\z)\\B)".to_string(),
        (c, true) => {
            let word = "[0-9A-Za-z_]";
            let (before, after) = (format!("(?<={word})"), format!("(?={word})"));
            let (not_before, not_after) = (format!("(?<!{word})"), format!("(?!{word})"));
            if c == 'b' {
                format!("(?:{before}(?!{word})|{not_before}{after})")
            } else {
                format!("(?:(?!\\A\\z)(?:{before}{after}|{not_before}{not_after}))")
            }
        }
        (_, false) => String::new(),
    }
}
