//! Replacement templates of `sub` and `expand`, read as Python reads them.

/// Part of a template.
#[derive(Debug)]
pub enum Piece {
    Text(String),
    Group(usize),
}

/// Why a template was refused.
#[derive(Debug)]
pub enum Failure {
    /// A `re.error` with its text.
    Pattern(String),
    /// An `IndexError`.
    Index(String),
}

fn error(message: &str, position: usize) -> Failure {
    Failure::Pattern(format!("{message} at position {position}"))
}

struct Reader<'a> {
    src: Vec<char>,
    i: usize,
    groups: usize,
    names: &'a [(String, usize)],
}

/// Reads a template. Group names and the group count belong to the pattern.
pub fn parse(
    template: &str,
    groups: usize,
    names: &[(String, usize)],
) -> Result<Vec<Piece>, Failure> {
    let mut reader = Reader {
        src: template.chars().collect(),
        i: 0,
        groups,
        names,
    };
    reader.pieces()
}

impl Reader<'_> {
    fn pieces(&mut self) -> Result<Vec<Piece>, Failure> {
        let mut pieces = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.src.get(self.i).copied() {
            self.i += 1;
            if c != '\\' {
                text.push(c);
                continue;
            }
            let start = self.i - 1;
            let Some(next) = self.src.get(self.i).copied() else {
                return Err(error("bad escape (end of pattern)", start));
            };
            self.i += 1;
            let group = match next {
                'g' => Some(self.named_group()?),
                '0' => {
                    let digits = self.digits(2, |c| ('0'..='7').contains(&c));
                    let value = u32::from_str_radix(&format!("0{digits}"), 8).unwrap_or(0);
                    text.push(char::from_u32(value & 0xff).unwrap_or('\0'));
                    None
                }
                '1'..='9' => self.numbered_group(next, start, &mut text)?,
                _ => {
                    match escape(next) {
                        Some(c) => text.push(c),
                        None if next.is_ascii_alphabetic() => {
                            return Err(error(&format!("bad escape \\{next}"), start));
                        }
                        None => {
                            text.push('\\');
                            text.push(next);
                        }
                    }
                    None
                }
            };
            if let Some(group) = group {
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(Piece::Group(group));
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        Ok(pieces)
    }

    fn digits(&mut self, count: usize, test: impl Fn(char) -> bool) -> String {
        let mut out = String::new();
        while out.len() < count
            && let Some(c) = self.src.get(self.i).copied().filter(|c| test(*c))
        {
            out.push(c);
            self.i += 1;
        }
        out
    }

    fn named_group(&mut self) -> Result<usize, Failure> {
        if self.src.get(self.i) != Some(&'<') {
            return Err(error("missing <", self.i));
        }
        self.i += 1;
        let mut name = String::new();
        loop {
            let Some(c) = self.src.get(self.i).copied() else {
                if name.is_empty() {
                    return Err(error("missing group name", self.i));
                }
                let length = name.chars().count();
                return Err(error("missing >, unterminated name", self.i - length));
            };
            self.i += 1;
            if c == '>' {
                if name.is_empty() {
                    return Err(error("missing group name", self.i - 1));
                }
                break;
            }
            name.push(c);
        }
        let length = name.chars().count() + 1;
        let is_name = name
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_alphabetic())
            && name.chars().all(|c| c == '_' || c.is_alphanumeric());
        let index = if is_name {
            let found = self.names.iter().find(|(known, _)| *known == name);
            let Some((_, index)) = found else {
                let name = crate::format::str_repr(&name);
                return Err(Failure::Index(format!("unknown group name {name}")));
            };
            *index
        } else if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
            let index: usize = name.parse().unwrap_or(usize::MAX);
            if index > self.groups {
                return Err(error(
                    &format!("invalid group reference {index}"),
                    self.i - length,
                ));
            }
            index
        } else {
            let name = crate::format::str_repr(&name);
            return Err(error(
                &format!("bad character in group name {name}"),
                self.i - length,
            ));
        };
        Ok(index)
    }

    /// A digit after a backslash is a group or, with three octal digits, a character.
    fn numbered_group(
        &mut self,
        first: char,
        start: usize,
        text: &mut String,
    ) -> Result<Option<usize>, Failure> {
        let mut digits = first.to_string();
        if let Some(second) = self.src.get(self.i).copied().filter(char::is_ascii_digit) {
            self.i += 1;
            digits.push(second);
            let octal = |c: char| ('0'..='7').contains(&c);
            if octal(first)
                && octal(second)
                && let Some(third) = self.src.get(self.i).copied().filter(|c| octal(*c))
            {
                self.i += 1;
                digits.push(third);
                let value = u32::from_str_radix(&digits, 8).unwrap_or(0);
                if value > 0o377 {
                    return Err(error(
                        &format!("octal escape value \\{digits} outside of range 0-0o377"),
                        start,
                    ));
                }
                text.push(char::from_u32(value).unwrap_or('\0'));
                return Ok(None);
            }
        }
        let index: usize = digits.parse().unwrap_or(usize::MAX);
        if index > self.groups {
            return Err(error(
                &format!("invalid group reference {index}"),
                self.i - digits.len(),
            ));
        }
        Ok(Some(index))
    }
}

const fn escape(c: char) -> Option<char> {
    Some(match c {
        'a' => '\x07',
        'b' => '\x08',
        'f' => '\x0c',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\x0b',
        '\\' => '\\',
        _ => return None,
    })
}
