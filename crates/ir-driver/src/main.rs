//! The `ir` CLI.
//!
//!   ir run FILE.ir [--emit=tokens|ast] [--time] [--error-format=json]
//!                [--color=auto|always|never]
//!   ir check FILE.ir [--show-modes] ...
//!   ir lex FILE.ir                stable token dump (see docs/USAGE.md)
//!   ir parse FILE.ir              stable AST dump (see docs/USAGE.md)
//!   ir explain CODE
//!   ir version | --version
//!
//! Exit codes: 0 success; 1 compile errors; 101 runtime panic (rustc
//! convention). Programs run on a stack sized to the call-depth
//! budget (see [`run_stack_bytes`]) so deep-but-legal recursion inside
//! the tree-walking interpreter works.

use std::process::ExitCode;

mod fmt;
mod modules;
mod repl;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match Cli::parse(&args) {
        Ok(cli) => cli.run(),
        Err(msg) => {
            eprintln!("error: {msg}");
            eprintln!();
            eprint!("{}", USAGE);
            ExitCode::from(2)
        }
    }
}

/// The run thread's stack, sized to the interpreter's call-depth
/// budget. A call level of the AST-walking evaluator costs ~61 KiB
/// of native stack measured on a debug-build call chain (512 MiB
/// held 8,000 `count` levels and overflowed at 9,000 — several
/// interpreter frames ride per language call); 96 KiB per level is
/// a 1.56x margin over that. The 64 MiB floor covers the expression
/// nesting and the non-recursive machinery; the cap keeps the raised
/// budgets at the historical 512 MiB (the front end's own runs pass
/// `--max-depth 16384`). Sizing matters because the reservation is
/// charged to the kernel's heuristic commit limit for the whole run:
/// the differential harnesses start many `ir` children side by side,
/// and the old blanket 512 MiB reservation could be DENIED under the
/// siblings' load (EAGAIN from pthread_create), which aborted the
/// CLI as a bare Rust panic with an empty stdout.
fn run_stack_bytes(max_depth: usize) -> usize {
    const PER_CALL: u64 = 96 * 1024;
    const FLOOR: u64 = 64 * 1024 * 1024;
    const CAP: u64 = 512 * 1024 * 1024;
    (max_depth as u64 * PER_CALL + FLOOR).min(CAP) as usize
}

const USAGE: &str = "\
ir — the Iridium compiler

USAGE:
    ir run FILE.ir [OPTIONS] [-- ARGS]  type-check, then run in the checked interpreter
    ir build FILE.ir [OPTIONS]      compile to a native executable
    ir check FILE.ir [OPTIONS]      type-check only
    ir lex FILE.ir                  print the token stream in the stable dump format
    ir parse FILE.ir                print the AST in the stable dump format
    ir fmt FILE.ir                  format in place (IRR_FMT_CHECK=1 to check only)
    ir repl [-- ARGS]               interactive REPL
    ir explain CODE                 long-form explanation of a diagnostic code
    ir --version | version          print the version
    ir --help | -h                  print this summary

OPTIONS:
    --emit=tokens|ast|mir|resolve-stable|types-stable
                                  dump tokens / AST / lowered MIR / resolutions
                                  / type tables instead of running
  --backend=tree|mir              execution tier (default tree; mir runs the
                                  Phase 4 MIR interpreter)
    --show-modes                    (check) print inferred parameter modes
    --time                          print per-stage timings to stderr
    --error-format=json             machine-readable diagnostics (one per line)
    --color=auto|always|never       terminal colors (default: auto)
    --deny-warnings                 treat warnings as errors
    --release                       (build) optimize; no leak tracking
    -o NAME | --out=NAME            (build) output executable name
    -- ARGS                         (run/repl) program arguments, returned by
                                  os.args() (native binaries read their own
                                  argv[1..] instead)
    --max-steps N                  (run) interpreter step budget
                                  (default 5000000; interpreters only —
                                  native code has no step counter)
    --max-depth N                  (run) interpreter call-depth budget
                                  (default 512, max 100000; interpreters
                                  only — native binaries read the same
                                  budget from IRR_MAX_DEPTH)

EXIT CODES:
    0    success (program ran, or no errors found)
    1    compile errors (or denied warnings)
    2    command-line misuse
    101  runtime panic (overflow, out-of-range, ...)
";

#[derive(Debug, PartialEq)]
enum Command {
    Run { file: String },
    Check { file: String },
    /// Phase 5: compile to a native executable.
    Build { file: String },
    Explain { code: String },
    /// Stage 2: the stable token dump (`ir lex`, see ir-lexer's
    /// `dump` module for the format).
    Lex { file: String },
    /// Stage 3: the stable AST dump (`ir parse`, see ir-parser's
    /// `dump` module for the format).
    Parse { file: String },
    /// Phase 8: format a source file in place.
    Fmt { file: String },
    /// Phase 8: interactive read-eval-print loop.
    Repl,
    Help,
    Version,
}

#[derive(Debug)]
struct Cli {
    cmd: Command,
    emit: Option<String>,
    backend: Backend,
    show_modes: bool,
    time: bool,
    json: bool,
    color: ir_diag::ColorMode,
    deny_warnings: bool,
    /// `ir build --release`
    release: bool,
    /// `ir build -o NAME`
    output: Option<String>,
    /// Everything after `--`: program arguments for `os.args()`
    /// (`ir run FILE.ir -- a b` / `ir repl -- a b`).
    prog_args: Vec<String>,
    /// `--max-steps N`: interpreter statement budget.
    max_steps: Option<u64>,
    /// `--max-depth N`: interpreter call-depth budget.
    max_depth: Option<usize>,
}

/// Execution tier for `ir run` (Phase 4): the Phase 2 tree-walker
/// (default; UI snapshots stay pinned to it) or the MIR interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Tree,
    Mir,
}

impl Cli {
    fn parse(args: &[String]) -> Result<Cli, String> {
        let mut cmd: Option<Command> = None;
        let mut emit = None;
        let mut backend = Backend::Tree;
        let mut show_modes = false;
        let mut time = false;
        let mut json = false;
        let mut color = ir_diag::ColorMode::Auto;
        let mut deny_warnings = false;
        let mut release = false;
        let mut output = None;
        let mut prog_args: Vec<String> = Vec::new();
        let mut max_steps = None;
        let mut max_depth = None;

        let mut it = args.iter();
        while let Some(a) = it.next() {
            let arg = a.as_str();
            // `--`: everything after is a program argument (os.args),
            // never an `ir` option — mirrors cargo test -- args
            if arg == "--" {
                prog_args.extend(it.cloned());
                break;
            }
            match arg {
                "run" | "check" | "build" => {
                    let file = it
                        .next()
                        .ok_or_else(|| format!("`{arg}` needs a file argument"))?
                        .clone();
                    cmd = Some(match arg {
                        "run" => Command::Run { file },
                        "build" => Command::Build { file },
                        _ => Command::Check { file },
                    });
                }
                "fmt" => {
                    let f = it
                        .next()
                        .ok_or_else(|| "`ir fmt` needs a file".to_string())?
                        .clone();
                    cmd = Some(Command::Fmt { file: f });
                }
                "repl" => {
                    cmd = Some(Command::Repl);
                }
                "explain" => {
                    let code = it
                        .next()
                        .ok_or_else(|| "`explain` needs a code like `ir explain IR0382`".to_string())?
                        .clone();
                    cmd = Some(Command::Explain { code });
                }
                "lex" => {
                    let f = it
                        .next()
                        .ok_or_else(|| "`ir lex` needs a file".to_string())?
                        .clone();
                    cmd = Some(Command::Lex { file: f });
                }
                "parse" => {
                    let f = it
                        .next()
                        .ok_or_else(|| "`ir parse` needs a file".to_string())?
                        .clone();
                    cmd = Some(Command::Parse { file: f });
                }
                "help" | "--help" | "-h" => cmd = Some(Command::Help),
                "version" | "--version" | "-V" => cmd = Some(Command::Version),
                "--show-modes" => show_modes = true,
                "--time" => time = true,
                "--error-format=json" => json = true,
                "--deny-warnings" => deny_warnings = true,
                "--release" => release = true,
                "--max-steps" => {
                    let v = it
                        .next()
                        .ok_or_else(|| "--max-steps needs a number".to_string())?
                        .clone();
                    max_steps = Some(v.parse::<u64>().map_err(|_| format!("--max-steps needs a number, got `{v}`"))?);
                }
                "--max-depth" => {
                    let v = it
                        .next()
                        .ok_or_else(|| "--max-depth needs a number".to_string())?
                        .clone();
                    max_depth = Some(v.parse::<usize>().map_err(|_| format!("--max-depth needs a number, got `{v}`"))?);
                }
                _ if arg.starts_with("--out=") => {
                    output = Some(arg["--out=".len()..].to_string());
                }
                "-o" => {
                    output = Some(
                        it.next()
                            .ok_or_else(|| "`-o` needs a name".to_string())?
                            .clone(),
                    );
                }
                _ if arg.starts_with("--emit=") => {
                    emit = Some(arg["--emit=".len()..].to_string());
                }
                _ if arg.starts_with("--max-steps=") => {
                    let v = &arg["--max-steps=".len()..];
                    max_steps = Some(v.parse::<u64>().map_err(|_| format!("--max-steps needs a number, got `{v}`"))?);
                }
                _ if arg.starts_with("--max-depth=") => {
                    let v = &arg["--max-depth=".len()..];
                    max_depth = Some(v.parse::<usize>().map_err(|_| format!("--max-depth needs a number, got `{v}`"))?);
                }
                "--backend=mir" => backend = Backend::Mir,
                "--backend=tree" => backend = Backend::Tree,
                _ if arg.starts_with("--color=") => {
                    color = match &arg["--color=".len()..] {
                        "auto" => ir_diag::ColorMode::Auto,
                        "always" => ir_diag::ColorMode::Always,
                        "never" => ir_diag::ColorMode::Never,
                        other => return Err(format!("unknown color mode `{other}`")),
                    };
                }
                other => return Err(format!("unknown option `{other}`")),
            }
        }

        let cmd = cmd.ok_or("no command given")?;
        let cli = Cli { cmd, emit, backend, show_modes, time, json, color, deny_warnings, release, output, prog_args, max_steps, max_depth };
        // validate budgets: >= 1, and depth is capped because the
        // interpreters recurse natively on fixed-size thread stacks
        if let Some(n) = cli.max_steps {
            if n == 0 {
                return Err("--max-steps must be at least 1".to_string());
            }
        }
        if let Some(n) = cli.max_depth {
            if n == 0 {
                return Err("--max-depth must be at least 1".to_string());
            }
            if n > 100_000 {
                return Err("--max-depth must be at most 100000 (the interpreters recurse on fixed-size stacks)".to_string());
            }
        }
        Ok(cli)
    }

    fn run(self) -> ExitCode {
        match &self.cmd {
            Command::Fmt { file } => {
                return self.cmd_fmt(&file);
            }
            Command::Repl => {
                return self.cmd_repl();
            }
            Command::Help => {
                print!("{}", USAGE);
                return ExitCode::SUCCESS;
            }
            Command::Version => {
                println!("ir {} (phase 8: modules, native backend, tooling)", env!("CARGO_PKG_VERSION"));
                ExitCode::SUCCESS
            }
            Command::Explain { code } => self.explain(code),
            Command::Lex { file } => {
                return self.cmd_lex(&file);
            }
            Command::Parse { file } => {
                return self.cmd_parse(&file);
            }
            Command::Check { file } => self.compile_and(FilePurpose::Check, file),
            Command::Run { file } => self.compile_and(FilePurpose::Run, file),
            Command::Build { file } => self.compile_and(FilePurpose::Build, file),
        }
    }

    fn explain(&self, code: &str) -> ExitCode {
        match ir_diag::explain::explain(code) {
            Some(text) => {
                println!("{code}:");
                println!();
                println!("{text}");
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("error: unknown diagnostic code `{code}`");
                let all = ir_diag::explain::all_codes().join(", ");
                eprintln!("known codes: {all}");
                ExitCode::from(2)
            }
        }
    }

    fn compile_and(&self, purpose: FilePurpose, path: &str) -> ExitCode {
        let t0 = std::time::Instant::now();
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {path}: {e}");
                return ExitCode::from(2);
            }
        };
        let read_t = t0.elapsed();

        // pipeline: lex -> parse -> analyze -> (run)
        let mut sm = ir_span::SourceMap::new();
        let file = sm.load(path, &src);
        let (toks, mut diags) = ir_lexer::tokenize(file, &src);
        let lex_t = std::time::Instant::now();

        let (mut chunk, pdiags) = ir_parser::parse(toks.clone());
        diags.extend(pdiags);
        let parse_t = std::time::Instant::now();

        // Phase 7 modules: expand require("...") into hoisted wrapper
        // functions before analysis (skipped when the parse failed).
        let mod_t = std::time::Instant::now();
        if !diags.iter().any(|d| d.level != ir_diag::Level::Warning) {
            let root = std::path::Path::new(path)
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_default();
            let loader = |p: &std::path::Path| -> Result<String, String> {
                std::fs::read_to_string(p).map_err(|e| e.to_string())
            };
            if let Err(d) = modules::expand_requires(&mut chunk.block, &root, &mut sm, &loader) {
                diags.push(d);
            }
        }
        let _ = mod_t;

        if self.emit.as_deref() == Some("tokens") {
            for t in &toks {
                let (l, c) = sm.get(file).map(|f| f.line_col(t.span.lo)).unwrap_or((0, 0));
                println!("{l:>4}:{c:<3} {:?}", t.tok);
            }
            return ExitCode::SUCCESS;
        }
        if self.emit.as_deref() == Some("ast") {
            println!("{chunk:#?}");
            return ExitCode::SUCCESS;
        }

        let analysis = ir_hir::analyze(&chunk, file);
        diags.extend(analysis.diags.clone());

        // Stage 4 oracle: the stable resolution dump (see
        // docs/USAGE.md). Printed even when the analysis found errors,
        // mirroring `ir parse` dumping recovered ASTs.
        if self.emit.as_deref() == Some("resolve-stable") {
            print!("{}", ir_hir::dump::resolve_stable(&analysis));
        }

        // Stage 4 oracle (slice 4b): the stable type-tables dump —
        // expression types, resolution rows, function signatures and
        // slot types. Same rules as resolve-stable.
        if self.emit.as_deref() == Some("types-stable") {
            print!("{}", ir_hir::dump::types_stable(&analysis));
        }

        // MIR: lower + ownership analyses (IR0384 partial moves,
        // IR0390 definite init, IR0502 iterator invalidation). Only
        // when the front end is clean — lowering assumes a valid HIR.
        let mir_analyze_t = std::time::Instant::now();
        let mut mir_dump: Option<String> = None;
        if !diags.iter().any(|d| d.level != ir_diag::Level::Warning) {
            let mir = ir_mir::lower::lower_program(&analysis);
            diags.extend(ir_mir::analysis::analyze(&mir));
            if self.emit.as_deref() == Some("mir") {
                mir_dump = Some(ir_mir::printer::print_program(&mir));
            }
        }
        let analyze_t = mir_analyze_t;
        let _ = analyze_t;

        if self.time {
            eprintln!("timing: read {read_t:?} | lex {lex_t:?}... internal");
        }

        if let Some(text) = mir_dump {
            print!("{text}");
        }

        // fatal compile errors?
        let has_errors = diags.iter().any(|d| d.level != ir_diag::Level::Warning);
        let denied = self.deny_warnings
            && diags.iter().any(|d| d.level == ir_diag::Level::Warning);
        if has_errors || denied {
            self.print_diags(&diags, &sm);
            return ExitCode::FAILURE;
        }
        if !diags.is_empty() {
            self.print_diags(&diags, &sm);
        }

        // --show-modes
        if self.show_modes {
            self.print_modes(&analysis);
        }

        if self.time {
            eprintln!(
                "timing: read {read_t:?} | lex+parse {parse_t:?}... | analyze {analyze_t:?}..."
            );
        }

        if purpose == FilePurpose::Check {
            if self.time {
                let total = t0.elapsed();
                eprintln!("timing: total {total:?}");
            }
            return ExitCode::SUCCESS;
        }

        // Phase 5: native build — Cranelift + cc
        if purpose == FilePurpose::Build {
            let mir = ir_mir::lower::lower_program(&analysis);
            // Output name: default to the source stem; add `.exe` on
            // Windows so the file is directly runnable (and so the
            // differential harness can spawn it).
            let default_name = || {
                let stem = std::path::Path::new(&path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "a.out".into());
                if cfg!(windows) {
                    format!("{stem}.exe")
                } else {
                    stem
                }
            };
            let name = self.output.clone().unwrap_or_else(default_name);
            let out_dir = std::path::Path::new(".");
            let t0 = std::time::Instant::now();
            match ir_codegen::object::build(&mir, &src, out_dir, &name, self.release) {
                Ok(paths) => {
                    if self.time {
                        eprintln!("timing: codegen+link {:?}", t0.elapsed());
                    }
                    println!("built {}", paths.exe.display());
                    return ExitCode::SUCCESS;
                }
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::FAILURE;
                }
            }
        }

        // run on a dedicated thread whose stack is sized to the
        // call-depth budget (see `run_stack_bytes`); the analysis is
        // borrowed into it, so a denied reservation can be retried
        // with a fresh closure instead of aborting
        let backend = self.backend;
        let prog_args = self.prog_args.clone();
        let max_steps = self.max_steps.unwrap_or(ir_interp::MAX_STEPS);
        let max_depth = self.max_depth.unwrap_or(ir_interp::MAX_CALL_DEPTH);
        let stack = run_stack_bytes(max_depth);
        let run_t = std::time::Instant::now();
        let out = std::thread::scope(|scope| {
            // The kernel's heuristic overcommit can DENY the stack
            // reservation while sibling `ir` processes hold their own
            // sized stacks (EAGAIN from pthread_create) — the
            // differential harnesses start tree/mir/native children
            // side by side, so the pressure is transient: retry the
            // reservation briefly before giving up with a clean CLI
            // error (a bare Rust panic here surfaces to the harness
            // as an empty driver stdout — no diagnostic at all).
            let mut last = String::new();
            for delay_ms in [0u64, 200, 800, 3000] {
                if delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                let builder = std::thread::Builder::new().stack_size(stack);
                match builder.spawn_scoped(scope, || {
                    let print = |line: &str| {
                        // a closed pipe (e.g. `ir run x.ir | head`) is not a
                        // crash: stop printing and let the run finish
                        use std::io::Write;
                        let mut o = std::io::stdout();
                        if writeln!(o, "{line}").is_err() {
                            return;
                        }
                    };
                    match backend {
                        Backend::Tree => ir_interp::run_full(&analysis, file, &prog_args, max_steps, max_depth, print),
                        Backend::Mir => {
                            let mir = ir_mir::lower::lower_program(&analysis);
                            // the forwarding closure only borrows `print`
                            // (itself non-capturing), so it is Send and the
                            // MIR runner can stream lines per line from its
                            // interpreter thread
                            let mut fwd = |l: &str| print(l);
                            match ir_mir::interp::run_full(&mir, &analysis, &prog_args, max_steps, max_depth, &mut fwd) {
                                ir_mir::interp::Outcome::Ok => ir_interp::Outcome::Ok,
                                ir_mir::interp::Outcome::Panic(d) => ir_interp::Outcome::Panic(d),
                                ir_mir::interp::Outcome::Exit(c) => ir_interp::Outcome::Exit(c),
                            }
                        }
                    }
                }) {
                    Ok(handle) => return Ok(handle.join().expect("runner thread panicked")),
                    Err(e) => last = format!("{e}"),
                }
            }
            Err(format!(
                "cannot reserve the {} MiB interpreter stack (last try: {last}); the system is out of memory — retry when it is less loaded",
                stack / (1024 * 1024)
            ))
        });
        let out = match out {
            Ok(o) => o,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::FAILURE;
            }
        };
        // both backends report the same Outcome shape
        match out {
            ir_interp::Outcome::Ok => {
                if self.time {
                    eprintln!("timing: run {run_t:?}... total {:?}", t0.elapsed());
                }
                ExitCode::SUCCESS
            }
            ir_interp::Outcome::Exit(code) => {
                // os.exit(code): the program asked to stop. Flush any
                // pending output, then pass the code through (the OS
                // keeps the low 8 bits on Unix).
                use std::io::Write;
                let _ = std::io::stdout().flush();
                ExitCode::from(code as u8)
            }
            ir_interp::Outcome::Panic(d) => {
                let all = vec![d];
                self.print_diags(&all, &sm);
                ExitCode::from(101)
            }
        }
    }

    /// Diagnostics go to stderr (rustc convention), program output to
    /// stdout — so pipes and CI logs behave like a real compiler.
    fn print_diags(&self, diags: &[ir_diag::Diagnostic], sm: &ir_span::SourceMap) {
        let mut out = String::new();
        if self.json {
            for d in diags {
                out.push_str(&ir_diag::json::render_json(d, sm));
            }
        } else {
            out.push_str(&ir_diag::render_all(diags, sm, self.color));
        }
        eprint!("{out}");
    }

    /// `ir lex FILE` — Stage 2: print the token stream in the stable
    /// dump format (ir-lexer's `dump` module) to stdout; lexical
    /// diagnostics go to stderr through the standard renderer, like
    /// `ir check`. Exit 1 when any diagnostic is an error. No parsing,
    /// no analysis: this is the oracle the self-hosted lexer
    /// (compiler/lexer.ir) is held against.
    fn cmd_lex(&self, path: &str) -> ExitCode {
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {path}: {e}");
                return ExitCode::from(2);
            }
        };
        let mut sm = ir_span::SourceMap::new();
        let file = sm.load(path, &src);
        let (toks, diags) = ir_lexer::tokenize(file, &src);
        for t in &toks {
            println!("{}", ir_lexer::stable_line(t));
        }
        if !diags.is_empty() {
            self.print_diags(&diags, &sm);
        }
        let has_errors = diags.iter().any(|d| d.level != ir_diag::Level::Warning);
        if has_errors {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    /// `ir parse FILE` — Stage 3: print the AST in the stable dump
    /// format (ir-parser's `dump` module) to stdout; lexical AND parse
    /// diagnostics go to stderr through the standard renderer, like
    /// `ir check`. Exit 1 when any diagnostic is an error. Lexing and
    /// parsing only — no module expansion, no analysis: this is the
    /// oracle the self-hosted parser (compiler/parser.ir) is held
    /// against.
    fn cmd_parse(&self, path: &str) -> ExitCode {
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {path}: {e}");
                return ExitCode::from(2);
            }
        };
        let mut sm = ir_span::SourceMap::new();
        let file = sm.load(path, &src);
        let (toks, mut diags) = ir_lexer::tokenize(file, &src);
        let (chunk, pdiags) = ir_parser::parse(toks);
        diags.extend(pdiags);
        print!("{}", ir_parser::dump::stable_dump(&chunk));
        if !diags.is_empty() {
            self.print_diags(&diags, &sm);
        }
        let has_errors = diags.iter().any(|d| d.level != ir_diag::Level::Warning);
        if has_errors {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    /// `ir fmt FILE`: parse, pretty-print, write back. Prints a diff
    /// summary line like rustfmt. `--check` (as `ir fmt FILE` with
    /// env IRR_FMT_CHECK=1) only verifies.
    fn cmd_fmt(&self, file: &str) -> ExitCode {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {file}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let mut sm = ir_span::SourceMap::new();
        let file_id = sm.load(file, src.clone());
        let (toks, lex_errs) = ir_lexer::tokenize(file_id, &src);
        if !lex_errs.is_empty() {
            eprintln!("error: {file} does not lex");
            return ExitCode::FAILURE;
        }
        let (chunk, p_errs) = ir_parser::parse(toks);
        if !p_errs.is_empty() {
            eprintln!("error: {file} does not parse");
            return ExitCode::FAILURE;
        }
        let formatted = crate::fmt::fmt_source(&chunk.block);
        if std::env::var_os("IRR_FMT_CHECK").is_some() {
            if formatted == src {
                println!("{file}: already formatted");
                return ExitCode::SUCCESS;
            }
            println!("{file}: would be reformatted");
            return ExitCode::FAILURE;
        }
        if formatted == src {
            println!("{file}: already formatted");
            return ExitCode::SUCCESS;
        }
        if std::fs::write(file, &formatted).is_err() {
            eprintln!("error: cannot write {file}");
            return ExitCode::FAILURE;
        }
        println!("{file}: reformatted");
        ExitCode::SUCCESS
    }

    /// `ir repl`: line-oriented REPL. Each line is wrapped as a chunk;
    /// `local` declarations persist across lines by accumulating them
    /// into a prelude.
    fn cmd_repl(&self) -> ExitCode {
        crate::repl::run(&self.prog_args)
    }

    fn print_modes(&self, an: &ir_hir::Analysis) {
        println!("inferred parameter modes:");
        for f in &an.program.funcs {
            if f.param_modes.is_empty() && !f.params.is_empty() {
                continue;
            }
            let params = f
                .params
                .iter()
                .zip(f.param_modes.iter())
                .map(|(p, m)| {
                    let name = &f.locals[*p].name;
                    format!("  {name}: {}", m.name())
                })
                .collect::<Vec<_>>()
                .join("\n");
            println!("  {}:\n{}", f.name, params);
        }
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum FilePurpose {
    Check,
    Run,
    /// Phase 5: native compilation via Cranelift + cc.
    Build,
}

#[cfg(test)]
mod stack_tests {
    use super::run_stack_bytes;

    #[test]
    fn sized_to_the_budget_with_a_deep_cap() {
        // the default budget (512 levels) reserves 112 MiB — a 4.6x drop
        // from the old blanket 512 MiB that the kernel's heuristic
        // overcommit could DENY under sibling drivers' load (EAGAIN
        // from pthread_create aborted the CLI as a bare panic with an
        // empty stdout)
        assert_eq!(run_stack_bytes(512), 112 * 1024 * 1024);
        // raised budgets keep the historical headroom (the front
        // end's own runs pass --max-depth 16384)
        assert_eq!(run_stack_bytes(16384), 512 * 1024 * 1024);
        // the floor covers the machinery even at a zero budget
        assert_eq!(run_stack_bytes(0), 64 * 1024 * 1024);
    }
}
