//! `ir repl` (Phase 8): a line-oriented REPL.
//!
//! Every entered line is appended to a growing prelude and the WHOLE
//! program is re-checked and run on the tree-walker each time —
//! simple, correct with the multi-pass analysis, and state persists
//! naturally (previous lines' declarations are still in scope).
//! Output from earlier lines repeats would be noise, so only the LAST
//! statement's prints are kept: each entry line runs as its own chunk
//! on top of a snapshot of all previous ones. Implementation: keep
//! `prelude` (all previous lines) + run `prelude + line`.

use std::io::{BufRead, Write};

pub fn run(args: &[String]) -> super::ExitCode {
    let stdin = std::io::stdin();
    let mut prelude = String::new();
    println!("Iridium REPL (v0.4) — Ctrl-D to exit");
    loop {
        print!("ir> ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                println!();
                return super::ExitCode::SUCCESS;
            }
            Ok(_) => {}
            Err(_) => return super::ExitCode::FAILURE,
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "exit" || line == "quit" {
            return super::ExitCode::SUCCESS;
        }
        // bare expressions echo their value (REPL convention): wrap
        // `x * 2` as `print(x * 2)` — only when the line is a lone
        // expression that is not already a call (calls print their
        // own output). Detect AFTER parse via the AST shape.
        let echo = |chunk_stmts: &[ir_parser::ast::Stmt]| -> bool {
            if chunk_stmts.len() == 1 {
                if let ir_parser::ast::Stmt::Expr(e) = &chunk_stmts[0] {
                    return !matches!(
                        e,
                        ir_parser::ast::Expr::Call { .. } | ir_parser::ast::Expr::MethodCall { .. }
                    );
                }
            }
            false
        };
        // 1. probe-parse the line alone to see if it needs echoing
        let mut sm = ir_span::SourceMap::new();
        let probe_id = sm.load("<repl>", format!("{line}\n"));
        let (probe_toks, probe_errs) = ir_lexer::tokenize(probe_id, &format!("{line}\n"));
        if !probe_errs.is_empty() {
            println!("  parse error");
            continue;
        }
        let (probe_chunk, _) = ir_parser::parse(probe_toks);
        // 2. build the real program: prelude + (echoed) line
        let program = if echo(&probe_chunk.block.stmts) {
            format!("{prelude}print({line})\n")
        } else {
            format!("{prelude}{line}\n")
        };
        // 3. lex + parse the whole program with aligned spans
        let file_id = sm.load("<repl>", program.clone());
        let (toks, lex_errs) = ir_lexer::tokenize(file_id, &program);
        if !lex_errs.is_empty() {
            println!("  parse error");
            continue;
        }
        let (chunk, p_errs) = ir_parser::parse(toks);
        if !p_errs.is_empty() {
            println!("  parse error");
            continue;
        }
        // expand requires relative to cwd (no-op for most REPL lines)
        let mut chunk = chunk;
        let loader = |p: &std::path::Path| std::fs::read_to_string(p).map_err(|e| e.to_string());
        if crate::modules::expand_requires(&mut chunk.block, std::path::Path::new("."), &mut sm, &loader).is_err() {
            println!("  module error");
            continue;
        }
        let all = ir_hir::analyze(&chunk, file_id);
        let mut errors = all.diags.clone();
        errors.extend(all.program.diags.clone());
        if !errors.is_empty() {
            let r = ir_diag::render_all(&errors, &sm, ir_diag::ColorMode::Never);
            print!("{r}");
            continue;
        }
        match ir_interp::run_with_args(&all, file_id, args, |s| println!("{s}")) {
            ir_interp::Outcome::Ok => {
                // keep the line only if the program ran clean
                prelude.push_str(line);
                prelude.push('\n');
            }
            ir_interp::Outcome::Exit(code) => {
                // os.exit in the REPL: stop the process with the code
                use std::io::Write;
                let _ = std::io::stdout().flush();
                return super::ExitCode::from(code as u8);
            }
            ir_interp::Outcome::Panic(d) => {
                let r = ir_diag::render(&d, &sm, ir_diag::ColorMode::Never);
                println!("{r}");
                // runtime panics still keep declarations (moved-state
                // is per-run), matching typical REPL behavior
                prelude.push_str(line);
                prelude.push('\n');
            }
        }
    }
}
