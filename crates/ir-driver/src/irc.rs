//! `irc` — the self-hosted `check` + `build`/`run` through the C
//! backend (docs/SELFHOST_NOTES.md, "The front-end milestone",
//! slices 4f and 5c).
//!
//! `irc check FILE` runs the self-hosted compiler (lexer, parser,
//! module expansion, the 4a–4d analysis, the 4f moveck/mode passes,
//! and the 4e lowering + all four MIR analyses — the natively built
//! `tests/selfhost/check-driver.ir`) and passes its output through
//! unchanged. Since slice 4f the front end implements EVERY
//! diagnostic `ir check` can emit after parsing, so there is nothing
//! left to delegate: no Rust `ir` invocation, no merge, no phantom
//! rule. The Rust side's role is reduced to what stage4.rs already
//! proves — the two compilers agree byte for byte on the whole corpus
//! — and to the interpreter tiers' execution crutch (IRC_FRONTEND_TIER
//! runs the .ir front end through the Rust interpreter binary, a
//! bootstrap aid for testing, not part of check's semantics).
//!
//! ```text
//! irc check FILE [--emit=resolve-stable|types-stable] [--show-modes]
//! ```
//!
//! The wrapper's own guards (everything else is pass-through): a
//! front end that exits 2 (it refused to read a file irc could read),
//! a front end whose exit code disagrees with its own diagnostics, a
//! missing dump shape when --emit/--show-modes asked for one, or a
//! missing modes header on a clean --show-modes run — each is a loud
//! `irc: internal error` with exit 2, never a silently-wrong result.
//!
//! The one platform-dependent text, the ENOENT message for an
//! unreadable MODULE file (a require that cannot load), is hardcoded
//! to Linux's wording on the .ir side and matches this platform's
//! Rust io::Error text — documented in docs/SELFHOST_NOTES.md.
//!
//! `irc build FILE -o OUT [--release]` (slice 5c): the natively built
//! `cgen-driver` (compiler/cgen.ir — the C emitter) runs the whole
//! self-hosted front end on FILE and emits a C translation unit,
//! which `cc` (IRR_CC) compiles against `rt/runtime.c` into a
//! standalone executable — no Rust compiler, no Cranelift; the
//! output runs on the C runtime alone. `irc run FILE [-- ARGS]`
//! builds to a temp executable and runs it, forwarding the exit
//! code (IRR_MAX_DEPTH budgets it like every native tier).
//!
//! `--release` (Stage 6 P0) is the profile flag, `ir build`'s mirror:
//! the emitted C boots with leak tracking off (irr_boot(0); SPEC
//! 8.1's checked arithmetic stays — the C runtime has no switch to
//! turn off, so release keeps every panic) and the link line moves
//! to -O2. Default emission is UNCHANGED — byte-identical to the
//! pre-P0 output — so the bootstrap fixpoint and the corpus
//! agreement keep pinning the debug profile; --release only changes
//! the output when it is asked for.
//!
//! Not bootstrap-honesty theater in the other direction either: the
//! Rust binary remains the DEFAULT `ir` everywhere; `irc` is the
//! opt-in self-hosted path.
//!
//! No workspace dependencies — the wrapper is std-only so it stays a
//! thin, auditable glue layer.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

const USAGE: &str = "\
irc — the self-hosted Iridium checker

The whole of `ir check` runs from the self-hosted compiler
(compiler/*.ir, natively built): the lexer, parser and module
expansion, the semantic analysis with the move checks and parameter
modes, and the four MIR ownership analyses. Nothing is delegated to
the Rust compiler; output is byte-identical to `ir check` (proven by
tests/stage4.rs on the whole corpus).

USAGE:
    irc check FILE [--emit=resolve-stable|types-stable] [--show-modes]
    irc build FILE [-o NAME | --out=NAME] [--release]
    irc run FILE [-- ARGS]

OPTIONS:
    --emit=resolve-stable   print the stable resolution dump (from the
                            .ir compiler) on stdout
    --emit=types-stable     print the stable type-tables dump (from
                            the .ir compiler) on stdout
    --show-modes            print the inferred parameter modes (like
                            `ir check --show-modes`; denied on error
                            runs, exactly like the CLI)
    --release               (build) the release profile: leak tracking
                            off in the emitted C (irr_boot(0), checked
                            arithmetic kept per SPEC 8.1), -O2 on the
                            cc link line
    -h, --help              print this help
    -V, --version           print the version

ENVIRONMENT:
    IRC_FRONTEND     the compiler: an executable (default: an
                     `irc-frontend` next to this binary, or on PATH), or
                     — with IRC_FRONTEND_TIER=tree|mir — the
                     check-driver.ir path, run through the `ir`
                     binary's interpreters (the test tiers).
    IRC_CGEN         the C-emission driver (default: a `cgen-driver`
                     next to this binary, or on PATH) — `build`/`run`
    IRC_RT           the directory holding runtime.c + runtime.h
                     (default: an `rt` next to this binary or in the
                     working directory) — `build`/`run`
    IRR_CC           the C compiler driver (default: cc) — `build`/`run`
    IRR_CFLAGS       extra flags for IRR_CC (split on whitespace)
    IRC_FRONTEND_TIER  native (default) | tree | mir
    IRC_IR            path to the Rust `ir` binary (default: an `ir`
                      next to this binary, or on PATH). Only used by
                      the tree/mir tiers to RUN the .ir front end —
                      never for checking.
    IRR_MAX_DEPTH     passed to a native front end (defaults to 16384 —
                      the self-hosted analyzer needs ~660+ frames on
                      its own source).

Not supported (deliberately): --json, --color, --deny-warnings,
--time, --emit=mir|tokens|ast, `lex`/`parse`/`repl`. --release is
build-only (like the plan's usage line; `ir run`'s mirror can be
added if a need appears).
";

// ---------------------------------------------------------------------------
// child processes
// ---------------------------------------------------------------------------

struct Out {
    stdout: String,
    stderr: String,
    code: i32,
}

fn spawn(cmd: &mut Command) -> Result<Out, String> {
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run {}: {e}", cmd.get_program().to_string_lossy()))?;
    Ok(Out {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
    })
}

/// Find an executable: $env (a path), else next to this binary, else
/// $PATH.
fn find_tool(env_name: &str, default_name: &str) -> PathBuf {
    if let Some(p) = std::env::var_os(env_name) {
        return PathBuf::from(p);
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(dir) = exe_dir {
        let cand = dir.join(default_name);
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from(default_name)
}

fn internal(msg: &str) -> ExitCode {
    eprintln!("irc: internal error: {msg}");
    eprintln!("irc: this is a bug in the wrapper or the self-hosted compiler, not in your program");
    ExitCode::from(2)
}

/// Which tier runs the .ir compiler. Native is the default; tree/mir
/// exist so the differential harness can drive the SAME wrapper on all
/// three tiers (the stage4 discipline) without shell-script glue.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tier {
    Native,
    Tree,
    Mir,
}

fn tier_from_env() -> Result<Tier, String> {
    match std::env::var("IRC_FRONTEND_TIER").as_deref() {
        Ok("") | Err(_) => Ok(Tier::Native),
        Ok("native") => Ok(Tier::Native),
        Ok("tree") => Ok(Tier::Tree),
        Ok("mir") => Ok(Tier::Mir),
        Ok(other) => Err(format!(
            "IRC_FRONTEND_TIER={other:?} (expected native, tree or mir)"
        )),
    }
}

/// Run the .ir compiler on `file`. Native: the executable directly
/// (NO_COLOR pinned, IRR_MAX_DEPTH defaulted to the analyzer's need).
/// tree/mir: `ir run <driver> [--backend=mir] -- <file> [--show-modes]`
/// — the exact invocations tests/stage4.rs uses for the interpreter
/// tiers.
fn run_frontend(
    tier: Tier,
    frontend: &PathBuf,
    ir: &PathBuf,
    file: &str,
    show_modes: bool,
) -> Result<Out, String> {
    match tier {
        Tier::Native => {
            let mut c = Command::new(frontend);
            c.arg(file).env("NO_COLOR", "1").env_remove("IRR_UI_BLESS");
            if show_modes {
                c.arg("--show-modes");
            }
            if std::env::var_os("IRR_MAX_DEPTH").is_none() {
                c.env("IRR_MAX_DEPTH", "16384");
            }
            spawn(&mut c)
        }
        Tier::Tree | Tier::Mir => {
            let mut c = Command::new(ir);
            c.arg("run").arg(frontend).env("NO_COLOR", "1").env_remove("IRR_UI_BLESS");
            if tier == Tier::Mir {
                c.arg("--backend=mir");
            }
            c.arg("--").arg(file);
            if show_modes {
                c.arg("--show-modes");
            }
            spawn(&mut c)
        }
    }
}

// ---------------------------------------------------------------------------
// the stdout mapping: the front end prints resolve-dump, types-dump,
// and (asked-for, clean runs only) the modes section; ir check prints
// just the requested slice(s)
// ---------------------------------------------------------------------------

/// Split the front end's stdout into (resolve, types, modes). The
/// resolve dump never contains a line starting `types `, and neither
/// dump contains a line starting `inferred parameter modes:` (the
/// dumps print no strings), so the byte splits are unambiguous.
fn split_stdout(out: &str) -> Result<(&str, &str, &str), String> {
    let types_at = out.find("\ntypes ").map(|i| i + 1);
    let Some(types_at) = types_at else {
        return Err(format!(
            "the .ir front end printed no types dump (stdout has no `types ` header):\n{}",
            &out[..out.len().min(500)]
        ));
    };
    let resolve = &out[..types_at];
    let rest = &out[types_at..];
    let modes_at = rest.find("\ninferred parameter modes:").map(|i| i + 1);
    match modes_at {
        Some(m) => Ok((resolve, &rest[..m], &rest[m..])),
        None => Ok((resolve, rest, "")),
    }
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

enum Emit {
    None,
    ResolveStable,
    TypesStable,
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(sub) = args.next() else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    match sub.as_str() {
        "-h" | "--help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        "-V" | "--version" => {
            println!("irc {} (self-hosted check)", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        "check" => {}
        "build" => return cmd_build(&args.collect::<Vec<_>>()),
        "run" => return cmd_run(&args.collect::<Vec<_>>()),
        other => {
            eprintln!("error: unknown subcommand `{other}` (check, build, run)");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    let mut file: Option<String> = None;
    let mut emit = Emit::None;
    let mut show_modes = false;
    for arg in args {
        match arg.as_str() {
            "--emit=resolve-stable" => emit = Emit::ResolveStable,
            "--emit=types-stable" => emit = Emit::TypesStable,
            "--show-modes" => show_modes = true,
            "--emit=mir" | "--emit=tokens" | "--emit=ast" => {
                eprintln!(
                    "error: --emit={} is not wired into irc's check-driver (run the mir-driver/parse-driver surfaces directly)",
                    arg.trim_start_matches("--emit=")
                );
                return ExitCode::from(2);
            }
            "--json" | "--color" | "--deny-warnings" | "--time" => {
                eprintln!("error: {arg} is not implemented in irc (see --help)");
                return ExitCode::from(2);
            }
            a if a.starts_with("--") => {
                eprintln!("error: unknown option {a}");
                eprint!("{USAGE}");
                return ExitCode::from(2);
            }
            a => {
                if file.replace(a.to_string()).is_some() {
                    eprintln!("error: multiple input files");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some(file) = file else {
        eprintln!("error: no input file");
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };

    // The unreadable-file path keeps the Rust binary's exact message
    // (main.rs) so even error exits stay byte-identical.
    if let Err(e) = std::fs::read_to_string(&file) {
        eprintln!("error: cannot read {file}: {e}");
        return ExitCode::from(2);
    }

    let tier = match tier_from_env() {
        Ok(t) => t,
        Err(e) => return internal(&e),
    };

    // the self-hosted compiler — the WHOLE of ir check since 4f
    let frontend = find_tool("IRC_FRONTEND", "irc-frontend");
    let ir = find_tool("IRC_IR", "ir");
    let fe = match run_frontend(tier, &frontend, &ir, &file, show_modes) {
        Ok(o) => o,
        Err(e) => return internal(&e),
    };
    if fe.code == 2 {
        // the front end's own unreadable-file exit — the wrapper just
        // read the file, so this cannot legitimately happen
        eprint!("{}", fe.stderr);
        return internal("the .ir front end refused to read a file irc could read");
    }
    // self-consistency: exit 1 iff its stderr holds an error block
    let fe_has_error = fe.stderr.contains("error[");
    if !((fe.code == 1 && fe_has_error) || (fe.code == 0 && !fe_has_error)) {
        return internal(&format!(
            "the .ir front end exited {} while its diagnostics say {}",
            fe.code,
            if fe_has_error { "error" } else { "clean" }
        ));
    }

    // stdout: slice the front end's dumps (+ modes) to what was asked
    let (resolve, types, modes) = match split_stdout(&fe.stdout) {
        Ok(s) => s,
        Err(e) => return internal(&e),
    };
    // a clean --show-modes run must carry the modes section
    if show_modes && !fe_has_error && modes.is_empty() {
        return internal(
            "a clean --show-modes run printed no modes section (no `inferred parameter modes:` header)",
        );
    }
    match emit {
        Emit::None => {}
        Emit::ResolveStable => {
            print!("{resolve}");
            if show_modes {
                print!("{modes}");
            }
        }
        Emit::TypesStable => {
            print!("{types}");
            if show_modes {
                print!("{modes}");
            }
        }
    }
    if matches!(emit, Emit::None) && show_modes {
        // --show-modes alone: the modes section, nothing else
        print!("{modes}");
    }

    // stderr + exit: the front end's own, verbatim
    eprint!("{}", fe.stderr);
    if fe.code == 1 {
        ExitCode::FAILURE
    } else if fe.code == 0 {
        ExitCode::SUCCESS
    } else {
        internal(&format!(
            "the .ir front end exited {} (expected 0 or 1)",
            fe.code
        ))
    }
}

// ---------------------------------------------------------------------------
// build / run (slice 5c): the C backend through cgen-driver + cc
// ---------------------------------------------------------------------------

/// Find the C-emission driver: $IRC_CGEN, else `cgen-driver` next to
/// this binary, else $PATH.
fn find_cgen_driver() -> PathBuf {
    find_tool("IRC_CGEN", "cgen-driver")
}

/// Find the C runtime directory (runtime.c + runtime.h): $IRC_RT,
/// else `rt` next to this binary, else `./rt`.
fn find_rt_dir() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("IRC_RT") {
        let p = PathBuf::from(p);
        if p.join("runtime.c").is_file() && p.join("runtime.h").is_file() {
            return Some(p);
        }
        return None; // an explicit IRC_RT that is wrong is an error, not a fallback
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(dir) = exe_dir {
        let cand = dir.join("rt");
        if cand.join("runtime.c").is_file() && cand.join("runtime.h").is_file() {
            return Some(cand);
        }
    }
    let cand = PathBuf::from("rt");
    if cand.join("runtime.c").is_file() && cand.join("runtime.h").is_file() {
        return Some(cand);
    }
    None
}

/// The shared pipeline: emit the C for `file` through the cgen
/// driver. Ok(stdout text) or an already-printed error + code.
/// `release` forwards the profile flag to the driver (FILE first,
/// flag after — the drivers' shared convention, check-driver's
/// --show-modes).
fn emit_c(file: &str, release: bool) -> Result<String, ExitCode> {
    let driver = find_cgen_driver();
    let mut c = Command::new(&driver);
    c.arg(file)
        .env("NO_COLOR", "1")
        .env_remove("IRR_UI_BLESS");
    if release {
        c.arg("--release");
    }
    if std::env::var_os("IRR_MAX_DEPTH").is_none() {
        c.env("IRR_MAX_DEPTH", "16384"); // the analyzer's own need, like the native front end
    }
    let out = match c.output() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: cannot run the C-emission driver {}: {e}", driver.display());
            return Err(ExitCode::from(2));
        }
    };
    let code = out.status.code().unwrap_or(-1);
    if code != 0 {
        // the front end's own diagnostics, verbatim (1 = a rejected
        // program; anything else is the wrapper's internal error)
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        if code == 1 {
            return Err(ExitCode::FAILURE);
        }
        eprintln!("irc: internal error: the C-emission driver exited {code}");
        return Err(ExitCode::from(2));
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.is_empty() {
        eprintln!("irc: internal error: the C-emission driver emitted no C text");
        return Err(ExitCode::from(2));
    }
    Ok(text)
}

/// cc the emitted text into `exe`. Ok(()) or an already-printed
/// error + code. The optimization level: -O1 by default, -O2 with
/// --release (the STAGE5_PLAN (d) design; the P0 A/B decides
/// whether the default itself flips). The strict -Wall -Wextra
/// -Werror -pedantic gates in the test harnesses are SEPARATE cc
/// lines and stay at -O1 — gcc's warning set is
/// optimization-dependent and the gate's meaning must not move.
fn link_c(
    c_path: &std::path::Path,
    rt_dir: &std::path::Path,
    exe: &std::path::Path,
    release: bool,
) -> Result<(), ExitCode> {
    let cc = std::env::var("IRR_CC").unwrap_or_else(|_| "cc".to_string());
    let mut c = Command::new(&cc);
    c.arg("-std=c11")
        .arg(if release { "-O2" } else { "-O1" })
        .arg("-I")
        .arg(rt_dir)
        .arg(c_path)
        .arg(rt_dir.join("runtime.c"))
        .arg("-lm")
        .arg("-lpthread")
        .arg("-o")
        .arg(exe);
    if let Ok(extra) = std::env::var("IRR_CFLAGS") {
        for f in extra.split_whitespace() {
            c.arg(f);
        }
    }
    let out = match c.output() {
        Ok(o) => o,
        Err(e) => {
            // a missing/unrunnable cc is a build failure (exit 1),
            // matching ir build's link-error path
            eprintln!("error: cannot run {cc}: {e}");
            return Err(ExitCode::FAILURE);
        }
    };
    if !out.status.success() {
        eprintln!("error: build failed ({cc}):\n{}", String::from_utf8_lossy(&out.stderr));
        return Err(ExitCode::FAILURE);
    }
    Ok(())
}

/// `irc build FILE [-o NAME | --out=NAME] [--release]`.
fn cmd_build(args: &[String]) -> ExitCode {
    let mut file: Option<String> = None;
    let mut out: Option<String> = None;
    let mut release = false;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-o" || a == "--out" {
            i += 1;
            match args.get(i) {
                Some(v) => out = Some(v.clone()),
                None => {
                    eprintln!("error: {a} needs a value");
                    return ExitCode::from(2);
                }
            }
        } else if let Some(v) = a.strip_prefix("--out=") {
            out = Some(v.to_string());
        } else if a == "--release" {
            release = true;
        } else if a.starts_with("--") {
            eprintln!("error: unknown option {a}");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        } else if file.replace(a.clone()).is_some() {
            eprintln!("error: multiple input files");
            return ExitCode::from(2);
        }
        i += 1;
    }
    let Some(file) = file else {
        eprintln!("error: no input file");
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    if let Err(e) = std::fs::read_to_string(&file) {
        eprintln!("error: cannot read {file}: {e}");
        return ExitCode::from(2);
    }
    let text = match emit_c(&file, release) {
        Ok(t) => t,
        Err(code) => return code,
    };
    let Some(rt_dir) = find_rt_dir() else {
        eprintln!("error: cannot find the C runtime (runtime.c + runtime.h): set IRC_RT to the directory holding them");
        return ExitCode::from(2);
    };
    let default_name = || {
        let stem = std::path::Path::new(&file)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "a.out".into());
        if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem
        }
    };
    let out = out.unwrap_or_else(default_name);
    // the emitted C stays next to the output for inspection (like
    // `ir build` keeps the object file)
    let c_path = std::path::Path::new(&out).with_extension("c");
    if let Err(e) = std::fs::write(&c_path, &text) {
        eprintln!("error: cannot write {}: {e}", c_path.display());
        return ExitCode::from(2);
    }
    if let Err(code) = link_c(&c_path, &rt_dir, std::path::Path::new(&out), release) {
        return code;
    }
    println!("built {out} (C: {})", c_path.display());
    ExitCode::SUCCESS
}

/// `irc run FILE [-- ARGS]` — build to a temp executable, run it,
/// forward the exit code (128+signal on a signal death, os.run's
/// convention). The temp .c and executable are removed afterwards.
fn cmd_run(args: &[String]) -> ExitCode {
    let split = args.iter().position(|a| a == "--");
    let (mine, prog_args) = match split {
        Some(at) => (&args[..at], &args[at + 1..]),
        None => (args, &args[..0]),
    };
    let mut file: Option<String> = None;
    for a in mine {
        if a.starts_with("--") {
            eprintln!("error: unknown option {a}");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
        if file.replace(a.clone()).is_some() {
            eprintln!("error: multiple input files");
            return ExitCode::from(2);
        }
    }
    let Some(file) = file else {
        eprintln!("error: no input file");
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    if let Err(e) = std::fs::read_to_string(&file) {
        eprintln!("error: cannot read {file}: {e}");
        return ExitCode::from(2);
    }
    let text = match emit_c(&file, false) {
        Ok(t) => t,
        Err(code) => return code,
    };
    let Some(rt_dir) = find_rt_dir() else {
        eprintln!("error: cannot find the C runtime (runtime.c + runtime.h): set IRC_RT to the directory holding them");
        return ExitCode::from(2);
    };
    let tag = format!("irr_cgen_run_{}", std::process::id());
    let c_path = std::env::temp_dir().join(format!("{tag}.c"));
    let exe = std::env::temp_dir().join(&tag);
    let _ = std::fs::remove_file(&exe); // a stale same-pid artifact (impossible, but cheap)
    if let Err(e) = std::fs::write(&c_path, &text) {
        eprintln!("error: cannot write {}: {e}", c_path.display());
        return ExitCode::from(2);
    }
    if let Err(code) = link_c(&c_path, &rt_dir, &exe, false) {
        let _ = std::fs::remove_file(&c_path);
        return code;
    }
    let status = Command::new(&exe).args(prog_args).status();
    let _ = std::fs::remove_file(&c_path);
    let _ = std::fs::remove_file(&exe);
    match status {
        Ok(st) => match st.code() {
            Some(c) => ExitCode::from(c as u8),
            None => {
                // signal death: os.run's 128+signal convention
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    if let Some(sig) = st.signal() {
                        return ExitCode::from((128 + sig) as u8);
                    }
                }
                ExitCode::from(101)
            }
        },
        Err(e) => {
            eprintln!("error: cannot run {}: {e}", exe.display());
            ExitCode::from(2)
        }
    }
}
