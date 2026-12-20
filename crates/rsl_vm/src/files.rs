//! Module `fs`.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, MAIN_SEPARATOR_STR, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::builtins::{given, natives, text};
use crate::bytes;
use crate::datetime::{self, DAY, DateTime, Moment, Zone};
use crate::error::{Raise, Result, io_error, raise, type_error};
use crate::value::{Native, Value};

/// Day number of 1970-01-01, counted from 0001-01-01 as the `datetime` module does.
const UNIX_DAY: i64 = 719_162;

/// Counts the temporary directories of this process, so that their names differ.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Number of names that `temp_dir` tries before it gives up.
const TEMP_TRIES: usize = 100;

pub static FUNCTIONS: &[Native] = natives! {
    "exists"("path") 1 |_, args| {
        Ok(Value::Bool(fs::exists(&**text(&args[0], "exists()")?).unwrap_or(false)))
    };
    "read"("path") 1 |_, args| {
        let path = text(&args[0], "read()")?;
        fs::read_to_string(&**path)
            .map(Value::str)
            .map_err(|error| io_error(&path, &error))
    };
    "read_bytes"("path") 1 |_, args| {
        let path = text(&args[0], "read_bytes()")?;
        fs::read(&**path)
            .map(bytes::value)
            .map_err(|error| io_error(&path, &error))
    };
    "write"("path", "data") 2 |_, args| store(args, "write()", false);
    "append"("path", "data") 2 |_, args| store(args, "append()", true);
    "remove"("path") 1 |_, args| remove(args);
    "remove_dir"("path", "recursive") 1 |_, args| remove_dir(args);
    "rename"("source", "target") 2 |_, args| rename(args);
    "copy"("source", "target") 2 |_, args| copy(args);
    "make_dir"("path", "parents") 1 |_, args| make_dir(args);
    "list_dir"("path") 0 |_, args| list_dir(args);
    "walk"("path") 0 |_, args| walk(args);
    "is_file"("path") 1 |_, args| {
        let path = text(&args[0], "is_file()")?;
        Ok(Value::Bool(fs::metadata(&**path).is_ok_and(|meta| meta.is_file())))
    };
    "is_dir"("path") 1 |_, args| {
        let path = text(&args[0], "is_dir()")?;
        Ok(Value::Bool(fs::metadata(&**path).is_ok_and(|meta| meta.is_dir())))
    };
    "size"("path") 1 |_, args| size(args);
    "modified"("path") 1 |_, args| modified(args);
    "temp_dir"() 0 |_, _| temp_dir();
    "join"("first", "second", "third", "fourth", "fifth", "sixth") 2 |_, args| join(args);
    "name"("path") 1 |_, args| {
        let path = text(&args[0], "name()")?;
        Ok(Value::str(last_part(&path)))
    };
    "stem"("path") 1 |_, args| {
        let path = text(&args[0], "stem()")?;
        let name = last_part(&path);
        Ok(Value::str(suffix_at(name).map_or(name, |index| &name[..index])))
    };
    "suffix"("path") 1 |_, args| {
        let path = text(&args[0], "suffix()")?;
        let name = last_part(&path);
        Ok(Value::str(suffix_at(name).map_or("", |index| &name[index..])))
    };
    "parent"("path") 1 |_, args| parent(args);
};

/// Reads a `bool` argument. An omitted argument gives `default`.
fn flag(args: &[Value], index: usize, default: bool, what: &str) -> Result<bool> {
    match given(args, index) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(type_error(format!(
            "{what} expects bool, found `{}`",
            other.type_name()
        ))),
    }
}

/// Writes text or bytes to a file, either replacing its contents or adding to them.
fn store(args: &[Value], what: &str, append: bool) -> Result {
    let path = text(&args[0], what)?;
    let result = match &args[1] {
        Value::Bytes(data) => save(&path, data, append),
        data => save(&path, text(data, what)?.as_bytes(), append),
    };
    result
        .map(|()| Value::None)
        .map_err(|error| io_error(&path, &error))
}

/// Writes bytes to a file. The file is created when it is missing.
fn save(path: &str, contents: &[u8], append: bool) -> io::Result<()> {
    if append {
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?
            .write_all(contents)
    } else {
        fs::write(path, contents)
    }
}

/// Error about a path that is of the wrong kind, such as a directory where a file is needed.
fn kind_error(path: &str, kind: ErrorKind, message: &str) -> Box<Raise> {
    io_error(path, &io::Error::new(kind, message))
}

/// Deletes a file, or a symbolic link itself.
fn remove(args: &[Value]) -> Result {
    let path = text(&args[0], "remove()")?;
    let meta = fs::symlink_metadata(&**path).map_err(|error| io_error(&path, &error))?;
    if meta.is_dir() {
        return Err(kind_error(
            &path,
            ErrorKind::IsADirectory,
            "Is a directory; use remove_dir",
        ));
    }
    fs::remove_file(&**path)
        .map(|()| Value::None)
        .map_err(|error| io_error(&path, &error))
}

/// Deletes an empty directory, or everything in it when `recursive` is true.
fn remove_dir(args: &[Value]) -> Result {
    let path = text(&args[0], "remove_dir()")?;
    let recursive = flag(args, 1, false, "remove_dir()")?;
    let meta = fs::symlink_metadata(&**path).map_err(|error| io_error(&path, &error))?;
    // A file must not reach `remove_dir_all`, which deletes files too.
    if !meta.is_dir() {
        return Err(kind_error(
            &path,
            ErrorKind::NotADirectory,
            "Not a directory",
        ));
    }
    let result = if recursive {
        fs::remove_dir_all(&**path)
    } else {
        fs::remove_dir(&**path)
    };
    result
        .map(|()| Value::None)
        .map_err(|error| io_error(&path, &error))
}

/// Names the path that is the problem: the source when it is missing, else the target.
fn culprit<'a>(source: &'a str, target: &'a str) -> &'a str {
    if fs::symlink_metadata(source).is_err() {
        source
    } else {
        target
    }
}

/// Renames a file, replacing the target when it exists.
fn rename(args: &[Value]) -> Result {
    let source = text(&args[0], "rename()")?;
    let target = text(&args[1], "rename()")?;
    fs::rename(&**source, &**target)
        .map(|()| Value::None)
        .map_err(|error| io_error(culprit(&source, &target), &error))
}

/// Copies a file.
fn copy(args: &[Value]) -> Result {
    let source = text(&args[0], "copy()")?;
    let target = text(&args[1], "copy()")?;
    // Some systems empty the target first, which would be the source.
    let same = fs::canonicalize(&**source)
        .is_ok_and(|from| fs::canonicalize(&**target).is_ok_and(|to| from == to));
    if same {
        let message = "source and target are the same file";
        return Err(io_error(&target, &io::Error::other(message)));
    }
    fs::copy(&**source, &**target)
        .map(|_| Value::None)
        .map_err(|error| io_error(culprit(&source, &target), &error))
}

/// Creates a directory. With `parents`, missing parent directories are created too.
fn make_dir(args: &[Value]) -> Result {
    let path = text(&args[0], "make_dir()")?;
    let parents = flag(args, 1, true, "make_dir()")?;
    let result = if parents {
        fs::create_dir_all(&**path)
    } else {
        fs::create_dir(&**path)
    };
    result
        .map(|()| Value::None)
        .map_err(|error| io_error(&path, &error))
}

/// Path argument that defaults to the current directory.
fn optional_path(args: &[Value], what: &str) -> Result<String> {
    match given(args, 0) {
        Some(value) => Ok(String::from(&**text(value, what)?)),
        None => Ok(String::from(".")),
    }
}

/// Sorted names of the entries of a directory.
fn list_dir(args: &[Value]) -> Result {
    let path = optional_path(args, "list_dir()")?;
    let mut names = Vec::new();
    let entries = fs::read_dir(&path).map_err(|error| io_error(&path, &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io_error(&path, &error))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(Value::list(names.into_iter().map(Value::str).collect()))
}

/// Sorted paths of all files below a directory, relative to it.
fn walk(args: &[Value]) -> Result {
    let path = optional_path(args, "walk()")?;
    let mut found = Vec::new();
    collect_files(Path::new(&path), Path::new(&path), &mut found)
        .map_err(|error| io_error(&path, &error))?;
    found.sort();
    Ok(Value::list(found.into_iter().map(Value::str).collect()))
}

/// Adds the files below `dir` to `found`, named relative to `root` with `/` as separator.
///
/// Directories are entered, but symbolic links to directories are skipped.
fn collect_files(root: &Path, dir: &Path, found: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            collect_files(root, &path, found)?;
        } else if !file_type.is_symlink() || links_to_file(&path)? {
            found.push(relative_name(root, &path));
        }
    }
    Ok(())
}

/// Whether a symbolic link leads to a file. A broken link leads to nothing.
fn links_to_file(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Path relative to `root`, with `/` between the parts on every system.
fn relative_name(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Size of a file in bytes.
fn size(args: &[Value]) -> Result {
    let path = text(&args[0], "size()")?;
    let len = fs::metadata(&**path)
        .map_err(|error| io_error(&path, &error))?
        .len();
    i64::try_from(len)
        .map(Value::Int)
        .map_err(|_| raise("OverflowError", "file size is too large"))
}

/// Time of the last change to a file, as an aware `datetime` in UTC.
fn modified(args: &[Value]) -> Result {
    let path = text(&args[0], "modified()")?;
    let time = fs::metadata(&**path)
        .and_then(|meta| meta.modified())
        .map_err(|error| io_error(&path, &error))?;
    let overflow = || raise("OverflowError", "modification time is out of range");
    let micros = micros_since_epoch(time).ok_or_else(overflow)?;
    let local = micros
        .checked_add(UNIX_DAY * DAY)
        .filter(|local| DateTime::in_range(*local))
        .ok_or_else(overflow)?;
    Ok(datetime::value(Moment::DateTime(DateTime {
        zone: Some(Zone::UTC),
        ..DateTime::naive(local)
    })))
}

/// Microseconds from the Unix epoch. The value is negative before it.
fn micros_since_epoch(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_micros()).ok(),
        Err(before) => i64::try_from(before.duration().as_micros())
            .ok()?
            .checked_neg(),
    }
}

/// Creates a directory that only its owner can use. On Unix the mode is set while it is made.
fn make_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
}

/// Creates a new private directory in the system's temporary directory and returns its path.
fn temp_dir() -> Result {
    let base = std::env::temp_dir();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    for _ in 0..TEMP_TRIES {
        let count = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("rsl-{}-{stamp}-{count}", std::process::id()));
        let shown = path.to_string_lossy();
        match make_private_dir(&path) {
            Ok(()) => return Ok(Value::str(shown.into_owned())),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error(&shown, &error)),
        }
    }
    Err(raise(
        "FileExistsError",
        "no free name for a temporary directory",
    ))
}

/// Joins path parts. A part that is absolute replaces the parts before it.
fn join(args: &[Value]) -> Result {
    let mut path = PathBuf::new();
    for part in args.iter().filter(|part| !matches!(part, Value::Undef)) {
        path.push(&**text(part, "join()")?);
    }
    Ok(Value::str(path.to_string_lossy().into_owned()))
}

/// Last part of a path, as `pathlib` gives it. `..` counts, while `/` and `.` do not.
fn last_part(path: &str) -> &str {
    match Path::new(path).components().next_back() {
        Some(Component::Normal(name)) => name.to_str().unwrap_or_default(),
        Some(Component::ParentDir) => "..",
        _ => "",
    }
}

/// Index of the dot that starts the suffix of a name. A leading dot does not start one.
fn suffix_at(name: &str) -> Option<usize> {
    name.rfind('.')
        .filter(|&index| index > 0 && index + 1 < name.len())
}

/// Directory that holds a path, as `pathlib` gives it.
fn parent(args: &[Value]) -> Result {
    let path = text(&args[0], "parent()")?;
    let given_path = Path::new(&**path);
    let parent = match given_path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => String::from("."),
        Some(parent) => parent.to_string_lossy().into_owned(),
        None if given_path.has_root() => String::from(MAIN_SEPARATOR_STR),
        None => String::from("."),
    };
    Ok(Value::str(parent))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    /// Returns the value of a result. The message leaves out the error, which may hold a path.
    fn must<T, E>(result: std::result::Result<T, E>) -> T {
        let Ok(value) = result else {
            panic!("unexpected error");
        };
        value
    }

    /// Argument value for a path.
    fn arg(path: &Path) -> Value {
        Value::str(path.to_string_lossy().into_owned())
    }

    /// Creates a new temporary directory.
    fn scratch() -> PathBuf {
        let Value::Str(path) = must(temp_dir()) else {
            panic!("temp_dir does not return str");
        };
        PathBuf::from(&**path)
    }

    /// Deletes a temporary directory with everything in it.
    fn remove_all(path: &Path) {
        must(remove_dir(&[arg(path), Value::Bool(true)]));
    }

    #[test]
    fn temp_dirs_are_private_and_unique() {
        let first = scratch();
        let second = scratch();
        let mode = must(fs::metadata(&first)).permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert_ne!(first, second);
        remove_all(&first);
        remove_all(&second);
    }

    #[test]
    fn walk_skips_links_to_directories() {
        let root = scratch();
        must(fs::create_dir(root.join("real")));
        must(fs::write(root.join("real").join("f.txt"), "x"));
        must(symlink(root.join("real"), root.join("link_dir")));
        must(symlink(
            root.join("real").join("f.txt"),
            root.join("link_file"),
        ));
        must(symlink(root.join("missing"), root.join("broken")));
        let mut found = Vec::new();
        must(collect_files(&root, &root, &mut found));
        found.sort();
        assert_eq!(found, ["link_file", "real/f.txt"]);
        remove_all(&root);
    }

    #[test]
    fn remove_deletes_only_the_link() {
        let root = scratch();
        let target = root.join("target.txt");
        must(fs::write(&target, "x"));
        let link = root.join("link.txt");
        must(symlink(&target, &link));
        must(remove(&[arg(&link)]));
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(target.exists());
        remove_all(&root);
    }

    #[test]
    fn remove_dir_keeps_what_links_lead_to() {
        let root = scratch();
        let outside = root.join("outside");
        must(fs::create_dir(&outside));
        must(fs::write(outside.join("keep.txt"), "x"));
        let tree = root.join("tree");
        must(fs::create_dir(&tree));
        must(symlink(&outside, tree.join("link")));
        must(remove_dir(&[arg(&tree), Value::Bool(true)]));
        assert!(!tree.exists());
        assert!(outside.join("keep.txt").exists());

        let link = root.join("dir_link");
        must(symlink(&outside, &link));
        assert!(remove_dir(&[arg(&link), Value::Bool(false)]).is_err());
        assert!(link.is_symlink());
        remove_all(&root);
    }

    #[test]
    fn remove_dir_never_deletes_a_file() {
        let root = scratch();
        let file = root.join("f.txt");
        must(fs::write(&file, "x"));
        assert!(remove_dir(&[arg(&file), Value::Bool(true)]).is_err());
        assert!(file.exists());
        remove_all(&root);
    }
}
