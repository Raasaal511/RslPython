//! What other files of the project provide to a file that imports them.
//!
//! Types are known by plain names, as at run time. When two files define classes of one name and
//! both reach a third file, the checker there trusts neither of them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rsl_diagnostics::SourceFile;
use rsl_parser::parse;

use crate::{Checker, ClassSig, EXCEPTIONS, FunctionSig, Module, Origin, StmtKind, Type, TypeEnv};

/// Place of a module on the disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// Source file, and whether it is the `__init__.rspy` of a package.
    File(PathBuf, bool),
    /// Package without `__init__.rspy`.
    Directory,
}

/// Finds a module in the directories where `import` looks.
#[must_use]
pub fn find_module(roots: &[PathBuf], name: &str) -> Option<Found> {
    let relative = name.replace('.', "/");
    let mut directory = None;
    for root in roots {
        let path = root.join(&relative);
        let init = path.join("__init__.rspy");
        if init.is_file() {
            return Some(Found::File(init, true));
        }
        let file = root.join(format!("{relative}.rspy"));
        if file.is_file() {
            return Some(Found::File(file, false));
        }
        if path.is_dir() {
            directory = Some(Found::Directory);
        }
    }
    directory
}

/// Replaces the leading dots of a relative import with the package they mean.
///
/// Returns `None` when the dots lead outside the package.
#[must_use]
pub fn absolute_module(package: &str, module: &str) -> Option<String> {
    let path = module.trim_start_matches('.');
    let dots = module.len() - path.len();
    if dots == 0 {
        return Some(module.to_string());
    }
    let mut package = package;
    for _ in 1..dots {
        package = package.rsplit_once('.').map_or("", |(parent, _)| parent);
    }
    match (package, path) {
        ("", _) => None,
        (package, "") => Some(package.to_string()),
        (package, path) => Some(format!("{package}.{path}")),
    }
}

/// What a module gives to files that import it.
#[derive(Debug, Default)]
struct Exports {
    /// Names of the module that mean a known class, with its original name.
    classes: HashMap<String, String>,
    /// Names of the module that mean a known function.
    functions: HashMap<String, FunctionSig>,
    /// Classes by original name, and the signatures of their methods.
    env: TypeEnv,
}

/// What is known about a file.
#[derive(Clone, Debug)]
enum Loaded {
    /// The file is being read at this depth, so it imports itself through other files.
    Running(usize),
    /// The file cannot be read or parsed.
    Unknown,
    /// The file was read while a file that it imports was still running at this depth.
    Partial(Rc<Exports>, usize),
    Ready(Rc<Exports>),
}

/// File that is being read.
#[derive(Debug)]
struct Reading {
    /// What the first reading of files that import each other found.
    earlier: Option<Rc<Exports>>,
}

/// What an import of a file finds.
enum Import {
    Known(Rc<Exports>),
    /// The file runs already, and nothing is known about it yet.
    Pending,
    Unknown,
}

/// Files that a program can import.
///
/// A file is read once. Files that import each other are read twice: the second time they know
/// what the first one found.
#[derive(Debug)]
pub struct Project {
    roots: Vec<PathBuf>,
    /// Names that mean modules of the interpreter and never a file.
    is_builtin: fn(&str) -> bool,
    loaded: RefCell<HashMap<PathBuf, Loaded>>,
    /// Files that are being read now, each imported by the one before.
    stack: RefCell<Vec<Reading>>,
    /// Lowest depth of a running file that the current one imports.
    lowest: Cell<usize>,
    /// Attributes that any file gives to objects of classes from elsewhere.
    attrs: Rc<RefCell<HashSet<String>>>,
}

impl Project {
    /// Creates a project that looks for modules in `roots`.
    #[must_use]
    pub fn new(roots: Vec<PathBuf>, is_builtin: fn(&str) -> bool) -> Self {
        Self {
            roots,
            is_builtin,
            loaded: RefCell::default(),
            stack: RefCell::default(),
            lowest: Cell::new(usize::MAX),
            attrs: Rc::default(),
        }
    }

    /// Creates a project with other directories that knows the same attributes.
    #[must_use]
    pub fn with_roots(&self, roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            is_builtin: self.is_builtin,
            loaded: RefCell::default(),
            stack: RefCell::default(),
            lowest: Cell::new(usize::MAX),
            attrs: Rc::clone(&self.attrs),
        }
    }

    /// Directories where modules are looked for.
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn find(&self, name: &str) -> Option<(PathBuf, bool)> {
        let root = name.split('.').next().unwrap_or(name);
        if (self.is_builtin)(name) || (self.is_builtin)(root) {
            return None;
        }
        match find_module(&self.roots, name)? {
            Found::File(path, is_package) => Some((path, is_package)),
            Found::Directory => None,
        }
    }

    /// Reads a module, its imports, and theirs.
    fn load(self: &Rc<Self>, name: &str) -> Option<(PathBuf, Import)> {
        let (path, is_package) = self.find(name)?;
        // One file may be reachable under several names.
        let path = path.canonicalize().unwrap_or(path);
        let around = name.rsplit_once('.').map_or("", |(parent, _)| parent);
        let package = if is_package { name } else { around };
        let known = self.loaded.borrow().get(&path).cloned();
        let import = match known {
            Some(Loaded::Ready(exports)) => Import::Known(exports),
            Some(Loaded::Unknown) => Import::Unknown,
            Some(Loaded::Running(depth)) => {
                let earlier = self.stack.borrow()[depth].earlier.clone();
                earlier.map_or_else(
                    || {
                        self.lowest.set(self.lowest.get().min(depth));
                        Import::Pending
                    },
                    Import::Known,
                )
            }
            Some(Loaded::Partial(exports, depth)) if self.is_first(depth) => {
                self.lowest.set(self.lowest.get().min(depth));
                Import::Known(exports)
            }
            Some(Loaded::Partial(exports, _)) => self.run(&path, package, Some(exports)),
            None => self.run(&path, package, None),
        };
        Some((path, import))
    }

    /// Returns true when the file at this depth is being read for the first time.
    fn is_first(&self, depth: usize) -> bool {
        let stack = self.stack.borrow();
        stack.get(depth).is_some_and(|file| file.earlier.is_none())
    }

    fn run(self: &Rc<Self>, path: &Path, package: &str, earlier: Option<Rc<Exports>>) -> Import {
        let depth = self.stack.borrow().len();
        let first = earlier.is_none();
        self.stack.borrow_mut().push(Reading { earlier });
        self.remember(path, Loaded::Running(depth));
        let outer = self.lowest.replace(usize::MAX);
        let exports = self.read(path, package).map(Rc::new);
        let lowest = self.lowest.replace(outer);
        self.stack.borrow_mut().pop();
        let Some(exports) = exports else {
            self.remember(path, Loaded::Unknown);
            return Import::Unknown;
        };
        if lowest < depth {
            self.lowest.set(outer.min(lowest));
            self.remember(path, Loaded::Partial(Rc::clone(&exports), lowest));
        } else if lowest == depth && first {
            return self.run(path, package, Some(exports));
        } else {
            self.remember(path, Loaded::Ready(Rc::clone(&exports)));
        }
        Import::Known(exports)
    }

    fn remember(&self, path: &Path, loaded: Loaded) {
        self.loaded.borrow_mut().insert(path.to_path_buf(), loaded);
    }

    fn read(self: &Rc<Self>, path: &Path, package: &str) -> Option<Exports> {
        let source = SourceFile::read(path).ok()?;
        let parsed = parse(&source.source);
        if parsed.diagnostics.has_errors() {
            return None;
        }
        let env = TypeEnv::of_project(Rc::clone(self), package, path);
        let mut checker = Checker::new(&env);
        checker.check_module(&parsed.module);
        checker.share_attrs();
        Some(checker.exports(&parsed.module))
    }
}

/// Lists the classes that a type mentions.
fn mentioned(ty: &Type, names: &mut Vec<String>) {
    match ty {
        Type::Class(name) => names.push(name.clone()),
        Type::ListOf(item) | Type::SetOf(item) | Type::TupleAll(item) => mentioned(item, names),
        Type::DictOf(pair) => {
            mentioned(&pair.0, names);
            mentioned(&pair.1, names);
        }
        Type::TupleOf(items) | Type::Union(items) => {
            for item in items {
                mentioned(item, names);
            }
        }
        _ => {}
    }
}

fn mentioned_in(sig: &FunctionSig, names: &mut Vec<String>) {
    mentioned(&sig.return_type, names);
    for param in &sig.params {
        mentioned(&param.ty, names);
    }
}

impl TypeEnv {
    /// Creates an environment for a file of a project.
    ///
    /// Relative imports start from `package`, which is empty for a program. `path` may name
    /// something that is not a file.
    #[must_use]
    pub fn of_project(project: Rc<Project>, package: &str, path: &Path) -> Self {
        Self {
            file: path.canonicalize().ok(),
            project: Some(project),
            package: package.to_string(),
            ..Self::default()
        }
    }

    /// Returns true when some file of the project gives objects the attribute.
    pub(crate) fn assigned_elsewhere(&self, name: &str) -> bool {
        let project = self.project.as_ref();
        project.is_some_and(|project| project.attrs.borrow().contains(name))
    }

    /// Signatures of methods that a class defines itself.
    fn own_methods<'a>(
        &'a self,
        class: &str,
    ) -> impl Iterator<Item = (&'a String, &'a FunctionSig)> {
        let members = self.classes.get(class).map(|sig| &sig.members);
        let constructor = format!("{class}.__init__");
        let names = members.into_iter().flatten();
        names
            .map(move |name| format!("{class}.{name}"))
            .filter(move |key| *key != constructor)
            .chain([format!("{class}.__init__")])
            .filter_map(|key| self.functions.get_key_value(&key))
    }

    /// Adds a class of another file. Returns false when nothing new became known.
    fn adopt_class(&mut self, name: &str, sig: ClassSig) -> bool {
        if let Some(known) = self
            .classes
            .get(name)
            .filter(|known| known.origin != Origin::Pending)
        {
            if sig.origin == Origin::Pending {
                return false;
            }
            let same = known.origin.is_file() && known.origin == sig.origin;
            if same && (!known.opaque || sig.opaque) {
                return false;
            }
            if !same {
                self.distrust(name);
                return false;
            }
        }
        // The checker knows builtin exceptions by the same plain names.
        let clashes = EXCEPTIONS.iter().any(|(known, _)| *known == name);
        self.classes.insert(name.to_string(), sig);
        if clashes {
            self.distrust(name);
        }
        !clashes
    }

    /// Forgets what is known about a name that means several classes.
    pub(crate) fn distrust(&mut self, name: &str) {
        self.ambiguous.insert(name.to_string());
        if let Some(sig) = self.classes.get_mut(name) {
            sig.opaque = true;
        }
    }

    /// Makes a name mean a class that has another name in its file.
    fn bind_class(&mut self, bound: &str, sig: ClassSig) {
        let known = self.classes.insert(bound.to_string(), sig);
        // A class that really has this name may be known through other imports.
        if known.is_some_and(|known| known.hidden) {
            self.distrust(bound);
        }
    }

    /// Adds classes of another file with everything that their fields and methods mention.
    fn adopt(&mut self, from: &Self, mut pending: Vec<String>) {
        while let Some(name) = pending.pop() {
            let Some(sig) = from.classes.get(&name) else {
                continue;
            };
            if from.ambiguous.contains(&name) {
                self.ambiguous.insert(name.clone());
            }
            let hidden = self.classes.get(&name).is_none_or(|known| known.hidden);
            let sig = ClassSig {
                hidden,
                ..sig.clone()
            };
            if !self.adopt_class(&name, sig.clone()) {
                continue;
            }
            pending.extend(sig.bases);
            for field in &sig.fields {
                mentioned(&field.ty, &mut pending);
            }
            for (key, method) in from.own_methods(&name) {
                mentioned_in(method, &mut pending);
                self.functions.insert(key.clone(), method.clone());
            }
        }
    }
}

impl Checker {
    /// Reads the files that an import runs, so that their assignments to attributes count.
    pub(crate) fn visit_import(&self, stmt: &StmtKind) {
        let env = &self.out.env;
        let Some(project) = &env.project else {
            return;
        };
        let (module, names) = match stmt {
            StmtKind::Import { module, .. } => (module, [].as_slice()),
            StmtKind::ImportFrom { module, names } => (module, names.as_slice()),
            _ => return,
        };
        let Some(module) = absolute_module(&env.package, module) else {
            return;
        };
        // `import app.users` runs `app` too.
        for (at, _) in module.match_indices('.') {
            project.load(&module[..at]);
        }
        project.load(&module);
        for (name, _) in names {
            project.load(&format!("{module}.{name}"));
        }
    }

    /// Declares what `from module import name as bound` binds. Returns a function's signature.
    ///
    /// A name that the module does not explain may still be used as an annotation.
    pub(crate) fn declare_import(
        &mut self,
        module: &str,
        name: &str,
        bound: &str,
        once: bool,
    ) -> Option<FunctionSig> {
        let env = &mut self.out.env;
        let found = env.project.clone().and_then(|project| {
            let module = absolute_module(&env.package, module)?;
            project.load(&module)
        });
        if once && let Some((_, Import::Known(exports))) = &found {
            if let Some(original) = exports.classes.get(name) {
                env.adopt(&exports.env, vec![original.clone()]);
                if let Some(sig) = env.classes.get_mut(original) {
                    // `from app import User as Person` does not bind `User`.
                    sig.hidden &= original != bound;
                    let sig = ClassSig {
                        original: Some(original.clone()),
                        hidden: false,
                        ..sig.clone()
                    };
                    if original != bound {
                        env.bind_class(bound, sig);
                    }
                    self.imported.insert(bound.to_string());
                    return None;
                }
            }
            if let Some(sig) = exports.functions.get(name) {
                let mut mentioned = Vec::new();
                mentioned_in(sig, &mut mentioned);
                env.adopt(&exports.env, mentioned);
                self.imported.insert(bound.to_string());
                return Some(sig.clone());
            }
        }
        let origin = match found {
            None => Origin::Here,
            Some((_, Import::Pending)) => Origin::Pending,
            Some((path, _)) => Origin::File(path),
        };
        let sig = ClassSig {
            opaque: true,
            original: Some(name.to_string()),
            origin,
            ..ClassSig::default()
        };
        if name != bound {
            env.bind_class(bound, sig.clone());
        }
        match env.classes.get_mut(name) {
            None => {
                env.classes.insert(name.to_string(), sig);
            }
            Some(known) => {
                known.hidden &= name != bound;
                // The same file may have given more about the class already.
                if known.origin == Origin::Pending {
                    *known = sig;
                } else if sig.origin != Origin::Pending
                    && (!sig.origin.is_file() || known.origin != sig.origin)
                {
                    env.distrust(name);
                }
            }
        }
        None
    }

    /// Tells the other files which attributes this one gives to objects.
    pub(crate) fn share_attrs(&self) {
        let env = &self.out.env;
        let Some(project) = &env.project else {
            return;
        };
        let mut attrs = project.attrs.borrow_mut();
        attrs.extend(self.written.iter().chain(&env.loose_attrs).cloned());
        // A base class may rely on what its subclasses here define.
        for sig in env.classes.values().filter(|sig| !sig.origin.is_file()) {
            let mut bases = sig.bases.iter().filter_map(|base| env.classes.get(base));
            if bases.any(|base| base.origin.is_file()) {
                attrs.extend(sig.members.iter().cloned());
                attrs.extend(sig.fields.iter().map(|field| field.name.clone()));
            }
        }
    }

    /// Lists what a checked module provides.
    fn exports(self, module: &Module) -> Exports {
        let mut exports = Exports::default();
        let mut env = self.out.env;
        let mut names = HashSet::new();
        crate::walk_statements(&module.body, &mut |stmt| {
            crate::bound_names(stmt, &mut |name| {
                names.insert(name);
            });
        });
        for name in names {
            if !self.stable.contains(name) && !self.imported.contains(name) {
                continue;
            }
            if let Some(sig) = env.functions.get(name) {
                exports.functions.insert(name.to_string(), sig.clone());
            } else if let Some(sig) = env.classes.get(name) {
                let original = sig.original.as_deref().unwrap_or(name).to_string();
                exports.classes.insert(name.to_string(), original);
            }
        }
        if let Some(path) = &env.file {
            for sig in env.classes.values_mut() {
                if sig.origin == Origin::Here && sig.original.is_none() {
                    sig.origin = Origin::File(path.clone());
                }
            }
        }
        // The project holds the exports, so they must not hold the project.
        env.project = None;
        exports.env = env;
        exports
    }
}
