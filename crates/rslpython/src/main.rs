//! `RslPython` command-line interface.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::thread;

use clap::{Parser, Subcommand};
use rsl_bytecode::disassemble;
use rsl_compiler::compile_source;
use rsl_diagnostics::{SourceFile, clean_source, print_diagnostics};
use rsl_types::{CheckOutput, Project, TypeEnv, check_source_in};
use rsl_vm::{STACK_SIZE, Session};

mod files;
mod testing;

/// Programs create many small objects, which this allocator handles faster.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(
    name = "rslpython",
    version,
    about = "RslPython interpreter",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Source file to execute.
    file: Option<PathBuf>,
    /// Execute a program passed as a string.
    #[arg(short = 'c', long = "command")]
    command_src: Option<String>,
    /// Type-check a file, or every file of a directory, without executing it.
    #[arg(long)]
    check: bool,
    /// Print bytecode for a file or `-c` program.
    #[arg(long)]
    disasm: bool,
    /// Arguments for the program, which see them as `sys.argv`. Options after the file are theirs.
    #[arg(value_name = "ARGS", trailing_var_arg = true)]
    args: Vec<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Run tests: functions `test_*` and classes `Test*` in files `test_*.rspy`.
    Test {
        /// Files and directories with tests. The default is the current directory.
        paths: Vec<PathBuf>,
        /// Run only tests whose names contain this text.
        #[arg(short = 'k', long)]
        filter: Option<String>,
    },
}

/// Splits the command line where the program begins: its arguments belong to the program, also
/// the ones that look like options.
fn split_program_arguments(all: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut head = Vec::new();
    let mut inline = false;
    let mut rest = all.into_iter().skip(1).peekable();
    head.push("rslpython".to_string());
    while let Some(arg) = rest.next() {
        let own = match arg.as_str() {
            "--check" | "--disasm" | "-h" | "--help" | "-V" | "--version" => true,
            "-c" | "--command" => {
                inline = true;
                head.push(arg);
                head.extend(rest.next());
                continue;
            }
            "test" if head.len() == 1 => {
                head.push(arg);
                head.extend(rest);
                return (head, Vec::new());
            }
            _ => {
                let attached =
                    arg.starts_with("--command=") || (arg.starts_with("-c") && arg != "-c");
                inline |= attached;
                // Unknown options stay in front, so that the parser reports them.
                attached || (arg.starts_with('-') && arg != "-" && !inline)
            }
        };
        if !own {
            let mut program = vec![arg];
            program.extend(rest);
            if !inline {
                head.push(program.remove(0));
            }
            return (head, program);
        }
        head.push(arg);
    }
    (head, Vec::new())
}

fn main() -> ExitCode {
    // An argument that is not valid text must not stop the program before it starts.
    let all = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned());
    let all = all.collect();
    let (head, program) = split_program_arguments(all);
    let mut cli = Cli::parse_from(head);
    let name = if cli.command_src.is_some() {
        "-c".to_string()
    } else {
        cli.file
            .as_ref()
            .map_or_default(|file| file.to_string_lossy().into_owned())
    };
    if cli.command_src.is_some() || cli.file.is_some() {
        let mut argv = vec![name];
        argv.extend(program.iter().cloned());
        rsl_vm::set_arguments(argv);
    }
    cli.args = program;
    // Deeply nested data needs more stack than the main thread usually has.
    thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(|| execute(cli))
        .ok()
        .and_then(|handle| handle.join().ok())
        .unwrap_or_else(|| ExitCode::from(101))
}

fn execute(cli: Cli) -> ExitCode {
    if let Some(Command::Test { paths, filter }) = cli.command {
        return testing::run(paths, &filter.unwrap_or_default());
    }
    if let Some(source) = cli.command_src {
        return run_inline(&source, cli.check, cli.disasm);
    }
    if let Some(file) = cli.file {
        if cli.check {
            return check_file(&file);
        }
        if cli.disasm {
            return disasm_file(&file);
        }
        return run_file(&file);
    }
    if cli.check || cli.disasm {
        eprintln!("rslpython: --check and --disasm need a file or -c program");
        return ExitCode::from(1);
    }
    repl()
}

fn run_inline(source: &str, check: bool, disasm: bool) -> ExitCode {
    let file = SourceFile::new("<string>", source);
    if check {
        let mut roots = configured_paths();
        roots.extend(std::env::current_dir());
        let project = Rc::new(Project::new(roots, rsl_vm::is_builtin));
        let output = check_source_in(source, &TypeEnv::of_project(project, "", Path::new("")));
        return if report_check(&file, &output) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }
    if disasm {
        return finish_disasm(&file, source);
    }
    finish_run(&file, source)
}

fn run_file(path: &Path) -> ExitCode {
    let Some((file, source)) = read_source(path) else {
        return ExitCode::from(1);
    };
    let mut paths = Vec::new();
    if let Some(parent) = path.parent() {
        paths.push(parent.to_path_buf());
    }
    finish_run_with_paths(&file, &source, &paths)
}

/// Directories where `import` looks before the ones of the program.
fn configured_paths() -> Vec<PathBuf> {
    std::env::var_os("RSLPYTHONPATH")
        .map_or_default(|paths| std::env::split_paths(&paths).collect())
}

/// Files that can be imported from each directory.
struct Projects {
    shared: Project,
    by_parent: HashMap<PathBuf, Rc<Project>>,
}

/// Describes the files that a checked file can import.
fn checked_env(path: &Path, root: Option<&Path>, projects: &mut Projects) -> TypeEnv {
    let current = std::env::current_dir().ok();
    let parent = path.parent().unwrap_or(path).to_path_buf();
    let mut roots = configured_paths();
    roots.push(parent.clone());
    roots.extend(root.map(Path::to_path_buf));
    roots.extend(current.clone());
    // A relative import needs the package, which a file knows only by its place.
    let place = path.canonicalize().ok();
    let root = root.and_then(|root| root.canonicalize().ok());
    let current = current.and_then(|current| current.canonicalize().ok());
    let inside = place.as_ref().and_then(|place| {
        let mut bases = current.iter().chain(&root);
        bases.find_map(|base| place.strip_prefix(base).ok()?.parent())
    });
    let parts = inside.into_iter().flat_map(Path::components);
    let parts: Vec<_> = parts
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let new = || Rc::new(projects.shared.with_roots(roots));
    let project = projects.by_parent.entry(parent).or_insert_with(new);
    TypeEnv::of_project(Rc::clone(project), &parts.join("."), path)
}

fn check_file(path: &Path) -> ExitCode {
    let mut projects = Projects {
        shared: Project::new(Vec::new(), rsl_vm::is_builtin),
        by_parent: HashMap::new(),
    };
    let directory = path.is_dir();
    let files = if directory {
        files::find(path, &|_| true)
    } else {
        vec![path.to_path_buf()]
    };
    let mut sources = Vec::new();
    let mut passed = true;
    for file in &files {
        if let Some((source, text)) = read_source(file) {
            let env = checked_env(file, directory.then_some(path), &mut projects);
            sources.push((source, text, env));
        } else {
            passed = false;
        }
    }
    // An attribute may be assigned in a file that nothing here imports.
    if directory {
        for (_, text, env) in &sources {
            let _ = check_source_in(text, env);
        }
    }
    for (file, text, env) in &sources {
        passed &= report_check(file, &check_source_in(text, env));
    }
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn disasm_file(path: &Path) -> ExitCode {
    let Some((file, source)) = read_source(path) else {
        return ExitCode::from(1);
    };
    finish_disasm(&file, &source)
}

fn finish_run(file: &SourceFile, source: &str) -> ExitCode {
    finish_run_with_paths(file, source, &[])
}

fn finish_run_with_paths(file: &SourceFile, source: &str, paths: &[PathBuf]) -> ExitCode {
    let mut session = Session::streaming();
    // Modules next to the program come before the ones in the current directory.
    for path in paths {
        session.add_search_path(path);
    }
    if let Ok(cwd) = std::env::current_dir() {
        session.add_search_path(cwd);
    }
    let output = session.run_file(&file.name, source);
    // The process ends now, so the system frees the memory faster than one object at a time.
    std::mem::forget(session);
    if let Some(code) = output.exit {
        exit_code(code)
    } else if output.diagnostics.has_errors() {
        print_diagnostics(&output.source, output.diagnostics.diagnostics());
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Exit code of the process for the code of `SystemExit`, which is below 256.
fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn report_check(file: &SourceFile, output: &CheckOutput) -> bool {
    let failed = output.diagnostics.has_errors();
    if failed {
        print_diagnostics(file, output.diagnostics.diagnostics());
    }
    !failed
}

fn finish_disasm(file: &SourceFile, source: &str) -> ExitCode {
    let output = compile_source(source);
    if output.diagnostics.has_errors() {
        print_diagnostics(file, output.diagnostics.diagnostics());
        return ExitCode::from(1);
    }
    output.module.map_or_else(
        || ExitCode::from(1),
        |module| {
            print!("{}", disassemble(&module));
            ExitCode::SUCCESS
        },
    )
}

fn repl() -> ExitCode {
    println!("RslPython {} (rslpython)", env!("CARGO_PKG_VERSION"));
    let end_of_input = if cfg!(windows) {
        "Ctrl-Z and Enter"
    } else {
        "Ctrl-D"
    };
    println!("Type exit() or {end_of_input} to quit.");
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut buffer = String::new();
    let mut session = Session::streaming();
    if let Ok(cwd) = std::env::current_dir() {
        session.add_search_path(cwd);
    }
    loop {
        let prompt = if buffer.is_empty() { ">>> " } else { "... " };
        print!("{prompt}");
        let _ = stdout.flush();
        let mut line = String::new();
        match stdin.read_line(&mut line) {
            Ok(0) => {
                println!();
                break;
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("failed to read input: {error}");
                return ExitCode::from(1);
            }
        }
        let trimmed = line.trim_end();
        if buffer.is_empty() && trimmed == ":quit" {
            break;
        }
        buffer.push_str(&clean_source(&line));
        if needs_more(&buffer) {
            continue;
        }
        let source = std::mem::take(&mut buffer);
        let output = session.run_interactive(&source);
        if let Some(code) = output.exit {
            return exit_code(code);
        }
        if output.diagnostics.has_errors() {
            print_diagnostics(&output.source, output.diagnostics.diagnostics());
        }
    }
    ExitCode::SUCCESS
}

/// Returns whether the REPL should read another line before running the input.
fn needs_more(source: &str) -> bool {
    let trimmed = source.trim_end();
    if trimmed.ends_with('\\') {
        return true;
    }
    let open = source.matches(['(', '[', '{']).count();
    if open > source.matches([')', ']', '}']).count() {
        return true;
    }
    // A block ends with an empty line.
    let starts_block = source
        .lines()
        .any(|line| line.trim_end().ends_with(':') || line.starts_with('@'));
    starts_block && !source.ends_with("\n\n")
}

fn read_source(path: &Path) -> Option<(SourceFile, String)> {
    match SourceFile::read(path) {
        Ok(file) => {
            let source = file.source.clone();
            Some((file, source))
        }
        Err(error) => {
            eprintln!("failed to read {}: {error}", path.display());
            Option::None
        }
    }
}
