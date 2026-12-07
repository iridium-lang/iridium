//! `irc` — the front-end-milestone wrapper (docs/SELFHOST_NOTES.md,
//! "The front-end milestone").
//!
//! `irc check FILE` runs the self-hosted front end (lexer, parser,
//! module expansion and the 4a–4d analysis — the natively built
//! `tests/selfhost/check-driver.ir`) and hands the rest of `ir check`
//! over to the Rust compiler, so the merged output is byte-identical
//! to `ir check FILE`:
//!
//! ```text
//! irc check FILE [--emit=resolve-stable|types-stable]
//! ```
//!
//! How the merge works (the stage4 harness's argument, packaged as a
//! tool): the .ir front end and the Rust front end have been proven
//! byte-identical on the whole corpus (tests/stage4.rs, slices
//! 4a–4d), and `ir check`'s stderr is exactly its front-end blocks
//! interleaved with the unported blocks (HIR moveck inside the final
//! analysis rounds, the MIR analyses appended after a clean HIR) plus
//! a summary line. So `irc` walks the Rust side's blocks in order:
//! the unported codes come from Rust, every other block must match
//! the .ir front end's next block byte-for-byte. Since slice 4e-2 the
//! front end itself lowers and runs definite-initialization (IR0390)
//! and partial moves (IR0384-MIR) when its front end is clean, so
//! those blocks are matched against the front end too — the handover
//! set is down to IR0382, the HIR half of IR0384 (split by message:
//! "was already moved" is 4f's moveck, "is missing" is 4e's),
//! IR0502/IR0503 (4e-3) and the registered-but-never-emitted IR0510.
//!
//! One legitimate asymmetry, the phantom rule: when the Rust front
//! end found an error it never lowers, so its output holds no MIR
//! blocks at all — but the .ir front end (which does not implement
//! the 4f moveck) may see a clean front end, lower anyway, and emit
//! IR0390/IR0384-MIR diagnostics the real pipeline never reaches
//! (e.g. a double `drop(x)`: Rust reports IR0384-HIR and stops; the
//! front end lowers and the second drop reads an uninitialized
//! slot). Those trailing blocks are dropped from the merge — they are
//! unobservable in `ir check`'s output by construction, and Rust's
//! blocks stay authoritative. If the two front ends ever disagree on
//! anything else, `irc` refuses to guess: it prints an
//! internal-divergence diagnostic and exits 2.
//!
//! `--emit=resolve-stable` / `--emit=types-stable` pass through from
//! the .ir side directly (byte-identical by construction). Anything
//! else `ir check` accepts (--json, --color, --deny-warnings,
//! --show-modes, --emit=mir/tokens/ast) is rejected: those surfaces
//! are 4e/4f/Stage-5 work.
//!
//! This is the front-end milestone, not honest bootstrap: the Rust
//! binary remains load-bearing for the ownership half. The Rust
//! analyzer stays the default everywhere; `irc` is opt-in.
//!
//! No workspace dependencies — the wrapper is std-only so it stays a
//! thin, auditable glue layer.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

/// The codes still handed over to the Rust side: the HIR moveck pass
/// (4f — IR0382, and the drop half of IR0384, split by message), the
/// two 4e-3 MIR analyses, and IR0510 (registered, never emitted,
/// 4f). Literally the set tests/stage4.rs filters out of the oracle;
/// IR0390 and the MIR half of IR0384 are 4e-2's and are matched
/// against the front end instead.
const HANDOVER_CODES: [&str; 4] = ["IR0382", "IR0502", "IR0503", "IR0510"];

/// The MIR analyses' diagnostic shapes: IR0390, the MIR half of
/// IR0384 ("`x` is missing … because a field was moved out of it";
/// the HIR half says "was already moved"), and the 4e-3 codes. A
/// Rust stderr holding none of these as errors means its front end
/// was clean and it lowered; any OTHER error block means it stopped
/// before the MIR half.
fn is_mir_analysis_block(b: &Block) -> bool {
    if b.code == "IR0390" || b.code == "IR0502" || b.code == "IR0503" {
        return true;
    }
    b.code == "IR0384" && first_line(&b.text).contains(" is missing ")
}

/// The first line of a rendered block (its `error[CODE]: message`
/// header).
fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or("")
}

const USAGE: &str = "\
irc — the Iridium front-end-milestone wrapper

The front end (lexer, parser, modules, the 4a–4d analysis, and since
4e-2 the definite-initialization + partial-move MIR analyses) runs
from the self-hosted compiler (compiler/*.ir, natively built); the
moveck pass (IR0382, the drop half of IR0384) and the 4e-3 analyses
(IR0502/IR0503) are delegated to the Rust `ir` binary. Output is
byte-identical to `ir check`.

USAGE:
    irc check FILE [--emit=resolve-stable|types-stable]

OPTIONS:
    --emit=resolve-stable   print the stable resolution dump (from the
                            .ir front end) on stdout
    --emit=types-stable     print the stable type-tables dump (from
                            the .ir front end) on stdout
    -h, --help              print this help
    -V, --version           print the version

ENVIRONMENT:
    IRC_FRONTEND     the front end: an executable (default: an
                     `irc-frontend` next to this binary, or on PATH), or
                     — with IRC_FRONTEND_TIER=tree|mir — the
                     check-driver.ir path, run through the `ir`
                     binary's interpreters (the test tiers).
    IRC_FRONTEND_TIER  native (default) | tree | mir
    IRC_IR            path to the Rust `ir` binary (default: an `ir`
                      next to this binary, or on PATH).
    IRR_MAX_DEPTH     passed to a native front end (defaults to 16384 —
                      the self-hosted analyzer needs ~660+ frames on
                      its own source).

Not supported (deliberately): --json, --color, --deny-warnings,
--show-modes, --emit=mir|tokens|ast, `run`/`build`/`lex`/`parse`.
";

// ---------------------------------------------------------------------------
// stderr blocks — the shape ir_diag::render emits (see render.rs):
// `error[IR0382]: title` … lines …, then the summary line. The stage4
// harness parses the same shape (keep_implemented_stderr).
// ---------------------------------------------------------------------------

struct Block {
    code: String,
    is_error: bool,
    text: String, // with trailing newline
}

/// Split rendered stderr into blocks, dropping the summary line.
/// Any line outside a block that is not a recognized summary line is
/// an unrecognized shape — the caller turns that into a loud failure
/// rather than a silently-wrong merge.
fn split_blocks(err: &str) -> Result<(Vec<Block>, usize, usize), String> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for line in err.lines() {
        let starts_block = (line.starts_with("error[") || line.starts_with("warning["))
            && line.contains("]: ");
        if starts_block {
            let code = line
                .split('[')
                .nth(1)
                .and_then(|rest| rest.split(']').next())
                .unwrap_or("")
                .to_string();
            let is_error = line.starts_with("error");
            if is_error {
                errors += 1;
            } else {
                warnings += 1;
            }
            blocks.push(Block {
                code,
                is_error,
                text: format!("{line}\n"),
            });
            continue;
        }
        // the summary lines (render.rs::render_all) — recomputed by
        // the caller, never merged
        if line.starts_with("error: could not compile due to ")
            || line.starts_with("warning: `")
        {
            continue;
        }
        match blocks.last_mut() {
            Some(b) => {
                b.text.push_str(line);
                b.text.push('\n');
            }
            None => {
                return Err(format!("unrecognized stderr shape: {line:?} precedes any diagnostic"));
            }
        }
    }
    Ok((blocks, errors, warnings))
}

fn summary_line(errors: usize, warnings: usize) -> String {
    if errors > 0 {
        let plural = if errors == 1 { "" } else { "s" };
        format!("error: could not compile due to {errors} previous error{plural}\n")
    } else if warnings > 0 {
        let plural = if warnings == 1 { "" } else { "s" };
        format!("warning: `{warnings}` warning{plural} emitted\n")
    } else {
        String::new()
    }
}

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
    eprintln!("irc: this is a bug in the wrapper or the self-hosted front end, not in your program");
    ExitCode::from(2)
}

/// Which tier runs the .ir front end. Native is the milestone's
/// default; tree/mir exist so the differential harness can drive the
/// SAME wrapper on all three tiers (the stage4 discipline) without
/// shell-script glue.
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

/// Run the front end on `file`. Native: the executable directly
/// (NO_COLOR pinned, IRR_MAX_DEPTH defaulted to the analyzer's need).
/// tree/mir: `ir run <driver> [--backend=mir] -- <file>` — the exact
/// invocations tests/stage4.rs uses for the interpreter tiers.
fn run_frontend(tier: Tier, frontend: &PathBuf, ir: &PathBuf, file: &str) -> Result<Out, String> {
    match tier {
        Tier::Native => {
            let mut c = Command::new(frontend);
            c.arg(file).env("NO_COLOR", "1").env_remove("IRR_UI_BLESS");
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
            spawn(&mut c)
        }
    }
}

// ---------------------------------------------------------------------------
// the merge
// ---------------------------------------------------------------------------

/// Walk the Rust blocks in order; the unported codes come from the
/// Rust side, every other block must match the .ir front end's next
/// block byte-for-byte (the 4a–4d + 4e-2 guarantee). Trailing
/// front-end blocks are legal ONLY as 4e-2 phantoms over an unclean
/// Rust front end (see the module doc). Returns the merged stderr.
fn merge_stderr(frontend_err: &str, rust_err: &str) -> Result<String, String> {
    let (f_blocks, _, _) = split_blocks(frontend_err)
        .map_err(|e| format!("the .ir front end's stderr: {e}"))?;
    let (r_blocks, r_errors, r_warnings) = split_blocks(rust_err)
        .map_err(|e| format!("the Rust `ir check` stderr: {e}"))?;

    // Did the Rust side lower? It runs the MIR analyses only on a
    // clean front end, so any non-MIR-analysis error block means it
    // stopped before them.
    let rust_lowered = !r_blocks
        .iter()
        .any(|b| b.is_error && !is_mir_analysis_block(b));

    let mut out = String::new();
    let mut errors = 0usize;
    let mut warnings = 0usize;
    let mut fi = 0usize;
    for rb in &r_blocks {
        let handed_over = HANDOVER_CODES.contains(&rb.code.as_str())
            || (rb.code == "IR0384" && !is_mir_analysis_block(rb));
        if handed_over {
            if rb.is_error {
                errors += 1;
            } else {
                warnings += 1;
            }
            out.push_str(&rb.text);
            continue;
        }
        let fb = f_blocks.get(fi).ok_or_else(|| {
            format!(
                "the Rust front end reports a diagnostic the .ir front end does not:\n{}",
                truncate(&rb.text, 12)
            )
        })?;
        if fb.text != rb.text {
            return Err(format!(
                "front-end diagnostics diverge at block {}:\n-- .ir front end --\n{}-- Rust ir check --\n{}",
                fi + 1,
                truncate(&fb.text, 12),
                truncate(&rb.text, 12)
            ));
        }
        if fb.is_error {
            errors += 1;
        } else {
            warnings += 1;
        }
        out.push_str(&fb.text);
        fi += 1;
    }
    if fi != f_blocks.len() {
        let leftover: Vec<&Block> = f_blocks[fi..].iter().collect();
        // the phantom rule: the Rust front end was unclean (it never
        // lowered, so it holds no MIR blocks to match), while the .ir
        // front end lowered anyway and may report 4e-2 diagnostics
        // the real pipeline never reaches
        let all_phantoms = !rust_lowered
            && leftover
                .iter()
                .all(|b| b.code == "IR0390" || (b.code == "IR0384" && is_mir_analysis_block(b)));
        if !all_phantoms {
            return Err(format!(
                "the .ir front end reports {} diagnostic(s) the Rust front end does not, e.g.:\n{}",
                leftover.len(),
                truncate(&leftover[0].text, 12)
            ));
        }
    }
    // defense in depth: the merged stream is exactly the Rust side's
    // block sequence, so the counts must agree with its own summary
    if (errors, warnings) != (r_errors, r_warnings) {
        return Err(format!(
            "merged diagnostic counts ({errors} errors, {warnings} warnings) disagree with the Rust side's own ({r_errors}, {r_warnings})"
        ));
    }
    out.push_str(&summary_line(errors, warnings));
    Ok(out)
}

fn truncate(s: &str, max_lines: usize) -> String {
    let mut out = String::new();
    for (i, line) in s.lines().enumerate() {
        if i >= max_lines {
            out.push_str("…\n");
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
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
            println!("irc {} (front-end milestone)", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        "check" => {}
        other => {
            eprintln!("error: unknown subcommand `{other}` (only `check` exists)");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    let mut file: Option<String> = None;
    let mut emit = Emit::None;
    for arg in args {
        match arg.as_str() {
            "--emit=resolve-stable" => emit = Emit::ResolveStable,
            "--emit=types-stable" => emit = Emit::TypesStable,
            "--emit=mir" | "--emit=tokens" | "--emit=ast" => {
                eprintln!(
                    "error: --emit={} is not implemented in irc (it is 4e/Stage-3 surface, not front-end)",
                    arg.trim_start_matches("--emit=")
                );
                return ExitCode::from(2);
            }
            "--json" | "--color" | "--deny-warnings" | "--show-modes" | "--time" => {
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

    // The unreadable-file path delegates to the Rust binary's exact
    // message (main.rs:327) so even error exits stay byte-identical.
    if let Err(e) = std::fs::read_to_string(&file) {
        eprintln!("error: cannot read {file}: {e}");
        return ExitCode::from(2);
    }

    let tier = match tier_from_env() {
        Ok(t) => t,
        Err(e) => return internal(&e),
    };

    // 1. the self-hosted front end (native tier by default; the
    //    interpreters plug in through IRC_FRONTEND_TIER)
    let frontend = find_tool("IRC_FRONTEND", "irc-frontend");
    let ir = find_tool("IRC_IR", "ir");
    let fe = match run_frontend(tier, &frontend, &ir, &file) {
        Ok(o) => o,
        Err(e) => return internal(&e),
    };
    if fe.code == 2 {
        // the driver's own unreadable-file exit — the wrapper just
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

    // 2. the Rust side — always (moveck blocks interleave with
    //    front-end errors even when the front end is not clean)
    let rs = {
        let mut c = Command::new(&ir);
        c.args(["check", &file]).env("NO_COLOR", "1").env_remove("IRR_UI_BLESS");
        match spawn(&mut c) {
            Ok(o) => o,
            Err(e) => return internal(&e),
        }
    };
    if rs.code == 2 {
        // unreadable (a race with our read) — pass through verbatim
        eprint!("{}", rs.stderr);
        return ExitCode::from(2);
    }
    let rs_has_error = rs.stderr.contains("error[");
    if !((rs.code == 1 && rs_has_error) || (rs.code == 0 && !rs_has_error)) {
        return internal(&format!(
            "Rust `ir check` exited {} while its diagnostics say {}",
            rs.code,
            if rs_has_error { "error" } else { "clean" }
        ));
    }

    // 3. merge
    let merged = match merge_stderr(&fe.stderr, &rs.stderr) {
        Ok(m) => m,
        Err(e) => return internal(&e),
    };

    // 4. stdout: the requested stable dump, from the .ir side
    match emit {
        Emit::None => {}
        Emit::ResolveStable | Emit::TypesStable => {
            let split = fe.stdout.find("\ntypes ").map(|i| i + 1);
            let (res, tys) = match split {
                Some(i) => (&fe.stdout[..i], &fe.stdout[i..]),
                None => {
                    return internal(
                        "the .ir front end printed no types dump (stdout has no `types ` header)",
                    )
                }
            };
            let chosen = if matches!(emit, Emit::ResolveStable) {
                res
            } else {
                tys
            };
            print!("{chosen}");
        }
    }

    // 5. stderr + exit, exactly ir check's rule (errors deny, warnings
    //    do not)
    eprint!("{merged}");
    if merged.contains("error[") {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(code: &str, is_error: bool, title: &str) -> String {
        let kind = if is_error { "error" } else { "warning" };
        format!("{kind}[{code}]: {title}\n  --> main.ir:1:1\n")
    }

    #[test]
    fn merge_takes_unported_from_rust_and_rest_from_frontend() {
        let fe = format!("{}{}", block("IR0101", true, "undefined"), block("IR0303", true, "arity"));
        let rs = format!(
            "{}{}{}",
            block("IR0382", true, "moved"),
            block("IR0101", true, "undefined"),
            block("IR0303", true, "arity")
        );
        let merged = merge_stderr(&fe, &rs).unwrap();
        assert_eq!(
            merged,
            format!(
                "{}{}{}error: could not compile due to 3 previous errors\n",
                block("IR0382", true, "moved"),
                block("IR0101", true, "undefined"),
                block("IR0303", true, "arity")
            )
        );
    }

    #[test]
    fn merge_matches_4e2_codes_from_the_frontend() {
        // a clean-both front end: Rust's IR0390 + IR0384-MIR blocks
        // must match the front end's byte-for-byte (they are 4e-2's)
        let fe = format!(
            "{}{}",
            block("IR0390", true, "`g` might not have a value yet on every path here"),
            block("IR0384", true, "`r` is missing `r.tags` because a field was moved out of it")
        );
        let rs = fe.clone();
        let merged = merge_stderr(&fe, &rs).unwrap();
        assert_eq!(
            merged,
            format!(
                "{}{}error: could not compile due to 2 previous errors\n",
                block("IR0390", true, "`g` might not have a value yet on every path here"),
                block("IR0384", true, "`r` is missing `r.tags` because a field was moved out of it")
            )
        );
        // a diverging IR0390 text is refused
        let rs2 = format!(
            "{}{}",
            block("IR0390", true, "`g` might not have a DIFFERENT message"),
            block("IR0384", true, "`r` is missing `r.tags` because a field was moved out of it")
        );
        assert!(merge_stderr(&fe, &rs2).is_err());
        // a Rust 4e-2 block the front end lacks is refused
        assert!(merge_stderr("", &rs).is_err());
    }

    #[test]
    fn merge_splits_ir0384_by_message() {
        // the HIR half ("was already moved") is 4f's: handed over
        let fe = block("IR0101", true, "undefined");
        let rs = format!(
            "{}{}",
            block("IR0384", true, "`f` was already moved, so it cannot be dropped here"),
            block("IR0101", true, "undefined")
        );
        let merged = merge_stderr(&fe, &rs).unwrap();
        assert!(merged.starts_with(&block("IR0384", true, "`f` was already moved, so it cannot be dropped here")));
    }

    #[test]
    fn merge_drops_phantom_4e2_blocks_over_an_unclean_rust_front_end() {
        // the double-drop shape: Rust's only error is the 4f moveck
        // (its front end never lowered), while the front end lowered
        // and found a phantom IR0390 — unobservable in ir check's
        // output, so dropped
        let fe = block("IR0390", true, "`f` might not have a value yet on every path here");
        let rs = block("IR0384", true, "`f` was already moved, so it cannot be dropped here");
        let merged = merge_stderr(&fe, &rs).unwrap();
        assert_eq!(
            merged,
            format!(
                "{}error: could not compile due to 1 previous error\n",
                block("IR0384", true, "`f` was already moved, so it cannot be dropped here")
            )
        );
        // but a leftover NON-4e-2 block is a real divergence
        let fe2 = format!(
            "{}{}",
            block("IR0390", true, "`f` might not have a value yet on every path here"),
            block("IR0101", true, "undefined")
        );
        assert!(merge_stderr(&fe2, &rs).is_err());
    }

    #[test]
    fn merge_rejects_frontend_4e2_extras_when_rust_lowered() {
        // Rust's front end was clean (only MIR-analysis errors), so it
        // ran the same analyses: a frontend block it does not have is
        // a divergence, not a phantom
        let fe = format!(
            "{}{}",
            block("IR0390", true, "`g` might not have a value yet on every path here"),
            block("IR0384", true, "`r` is missing `r.tags` because a field was moved out of it")
        );
        let rs = block("IR0390", true, "`g` might not have a value yet on every path here");
        assert!(merge_stderr(&fe, &rs).is_err());
    }

    #[test]
    fn merge_detects_every_divergence_shape() {
        let fe = format!("{}{}", block("IR0101", true, "undefined"), block("IR0303", true, "arity"));
        // a front-end block altered
        let rs = format!("{}{}", block("IR0101", true, "undefined!"), block("IR0303", true, "arity"));
        assert!(merge_stderr(&fe, &rs).is_err());
        // a front-end block the Rust side does not have
        let rs = block("IR0101", true, "undefined");
        assert!(merge_stderr(&fe, &rs).is_err());
        // a Rust front-end block the .ir side does not have
        let rs = format!("{}{}{}", block("IR0101", true, "undefined"), block("IR0303", true, "arity"), block("IR0410", true, "field"));
        assert!(merge_stderr(&fe, &rs).is_err());
        // clean vs clean is fine
        assert_eq!(merge_stderr("", "").unwrap(), "");
    }

    #[test]
    fn summary_counts_follow_render_all() {
        assert_eq!(summary_line(1, 0), "error: could not compile due to 1 previous error\n");
        assert_eq!(summary_line(2, 1), "error: could not compile due to 2 previous errors\n");
        assert_eq!(summary_line(0, 1), "warning: `1` warning emitted\n");
        assert_eq!(summary_line(0, 2), "warning: `2` warnings emitted\n");
        assert_eq!(summary_line(0, 0), "");
    }

    #[test]
    fn split_rejects_stray_lines_before_blocks() {
        assert!(split_blocks("not a diagnostic\n").is_err());
        let (blocks, e, w) =
            split_blocks(&format!("{}warning: `1` warning emitted\n", block("IR0303", true, "x")))
                .unwrap();
        assert_eq!((blocks.len(), e, w), (1, 1, 0));
        assert_eq!(blocks[0].code, "IR0303");
    }
}
