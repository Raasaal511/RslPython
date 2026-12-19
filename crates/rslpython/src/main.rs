//! `RslPython` command-line interface.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use clap::Parser;
use rsl_bytecode::disassemble;
use rsl_compiler::compile_source;
use rsl_diagnostics::{SourceFile, clean_source, print_diagnostics};
use rsl_types::check_source;
use rsl_vm::{STACK_SIZE, Session};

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
    /// Source file to execute.
    file: Option<PathBuf>,
    /// Execute a program passed as a string.
    #[arg(short = 'c', long = "command")]
    command_src: Option<String>,
    /// Type-check a file without executing it.
    #[arg(long)]
    check: bool,
    /// Print bytecode for a file or `-c` program.
    #[arg(long)]
    disasm: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Deeply nested data needs more stack than the main thread usually has.
    thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(|| execute(cli))
        .ok()
        .and_then(|handle| handle.join().ok())
        .unwrap_or_else(|| ExitCode::from(101))
}

fn execute(cli: Cli) -> ExitCode {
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
        return finish_check(&file, source);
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

fn check_file(path: &Path) -> ExitCode {
    let Some((file, source)) = read_source(path) else {
        return ExitCode::from(1);
    };
    finish_check(&file, &source)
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
    if output.diagnostics.has_errors() {
        print_diagnostics(&output.source, output.diagnostics.diagnostics());
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn finish_check(file: &SourceFile, source: &str) -> ExitCode {
    let output = check_source(source);
    if output.diagnostics.has_errors() {
        print_diagnostics(file, output.diagnostics.diagnostics());
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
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
        if buffer.is_empty() && (trimmed == "exit()" || trimmed == "quit()" || trimmed == ":quit") {
            break;
        }
        buffer.push_str(&clean_source(&line));
        if needs_more(&buffer) {
            continue;
        }
        let source = std::mem::take(&mut buffer);
        let output = session.run_interactive(&source);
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
