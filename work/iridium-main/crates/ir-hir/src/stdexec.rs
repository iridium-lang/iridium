//! Stdlib execution semantics, shared by the MIR interpreter and the
//! native runtime (`ir-rt`) so both tiers produce identical output.
//! The tree-walker (`ir-interp`) mirrors the same semantics with its
//! own `Value` type (kept in sync by the differential suite).
//!
//! All string handling is UTF-8 by **code point**, 1-based, checked —
//! identical to the indexing rules in SPEC §6/§7.

use crate::stdfn::StdFn;

/// What a std function needs from its host.
pub trait StdHost {
    type Val: Clone;

    fn as_int(&self, v: &Self::Val) -> Option<i64>;
    fn as_float(&self, v: &Self::Val) -> Option<f64>;
    /// Strings by value (hosts store them ref-counted/owned).
    fn as_str(&self, v: &Self::Val) -> Option<String>;
    fn as_array(&self, v: &Self::Val) -> Option<Vec<Self::Val>>;
    fn array_len(&self, v: &Self::Val) -> Option<i64>;
    /// Push one element onto the array carried by `v` (mutates in
    /// place — the argument is a variable).
    fn array_push(&self, v: &Self::Val, elem: Self::Val) -> Result<(), String>;
    /// Remove and return the element at 1-based `i`.
    fn array_remove(&self, v: &Self::Val, i: i64) -> Result<Self::Val, String>;
    /// Sort in place (ascending; ints/floats/strings; mixed → error).
    fn array_sort(&self, v: &Self::Val) -> Result<(), String>;
    /// Reverse in place.
    fn array_reverse(&self, v: &Self::Val) -> Result<(), String>;

    fn mk_int(&self, i: i64) -> Self::Val;
    fn mk_float(&self, f: f64) -> Self::Val;
    fn mk_str(&self, s: String) -> Self::Val;
    fn mk_bool(&self, b: bool) -> Self::Val;
    fn mk_nil(&self) -> Self::Val;
    /// `Opt(int)`: `None` renders as nil.
    fn mk_opt_int(&self, o: Option<i64>) -> Self::Val;
    fn mk_array(&self, items: Vec<Self::Val>) -> Self::Val;
    /// Display form (same as `print`/`tostring`).
    fn show(&self, v: &Self::Val) -> String;
    /// Deep structural equality (for `table.contains`).
    fn val_eq(&self, a: &Self::Val, b: &Self::Val) -> bool;
}

/// Float rendering identical to `print`/`tostring`
/// (`50.0` keeps the `.0`, others use the shortest round-trip).
pub fn fmt_float(f: f64) -> String {
    if f.fract() == 0.0 && f.is_finite() {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

/// `tonumber(s, base)` (F0, SPEC §2.4): parse `s` as a base-`base`
/// integer with EXACTLY `i64::from_str_radix`'s grammar — an
/// optional `+`/`-` sign, then one or more digits `0-9`/`a-z`/`A-Z`
/// (case-folded), and nothing else (no whitespace trim, no `0x`
/// prefix). Returns `None` on every parse error: empty or sign-only
/// input, a stray character, and overflow — including the `i64::MIN`
/// edge (`-9223372036854775808` parses; `+9223372036854775808`
/// overflows). A `base` outside `2..=36` is `None` too
/// (`from_str_radix` panics there; the language returns nil instead
/// of panicking). One shared implementation, used by the tree
/// interpreter, the MIR interpreter and `ir-rt`'s `irrt_tonumber2` —
/// `rt/runtime.c`'s `rt_parse_i64_radix` mirrors it byte for byte.
pub fn parse_int_radix(s: &str, base: i64) -> Option<i64> {
    if !(2..=36).contains(&base) {
        return None;
    }
    i64::from_str_radix(s, base as u32).ok()
}

/// `{}`-slot formatting (SPEC §13 `string.format`): every `{}` is
/// replaced by the next argument's display form; `{{`/`}}` escape.
pub fn format_slots(fmt: &str, args: &[String]) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    let mut next = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                } else if chars.peek() == Some(&'}') {
                    chars.next();
                    if next >= args.len() {
                        return Err(format!(
                            "not enough values for the format string: slot {} of {}",
                            next + 1,
                            args.len()
                        ));
                    }
                    out.push_str(&args[next]);
                    next += 1;
                } else {
                    return Err("format string expects `{}` or `{{`".to_string());
                }
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    return Err("a single `}` in a format string must be written `}}`".to_string());
                }
            }
            _ => out.push(c),
        }
    }
    Ok(out)
}

/// Checked 1-based inclusive slice over code points (string.sub
/// semantics: clamping like Lua's, never a panic). Walks the
/// iterator — no Vec<char> of the whole string per call (the
/// self-hosted lexer slices every token out of its source).
fn cps_sub(s: &str, from: i64, to: Option<i64>) -> String {
    let n = s.chars().count() as i64;
    let from = from.clamp(1, n + 1);
    let to = to.unwrap_or(n).clamp(from - 1, n);
    if from > to {
        return String::new();
    }
    s.chars()
        .skip((from - 1) as usize)
        .take((to - from + 1) as usize)
        .collect()
}

/// Total-order comparison for `table.sort`: ints/floats numerically,
/// strings lexicographically; mixed types are an error.
fn sort_cmp<H: StdHost>(h: &H, a: &H::Val, b: &H::Val) -> Result<std::cmp::Ordering, String> {
    use std::cmp::Ordering;
    let fa = h.as_float(a);
    let fb = h.as_float(b);
    if let (Some(x), Some(y)) = (fa, fb) {
        return Ok(x.partial_cmp(&y).unwrap_or(Ordering::Equal));
    }
    let sa = h.as_str(a);
    let sb = h.as_str(b);
    if let (Some(x), Some(y)) = (sa, sb) {
        return Ok(x.cmp(&y));
    }
    let na = h.as_int(a);
    let nb = h.as_int(b);
    if let (Some(x), Some(y)) = (na, nb) {
        return Ok(x.cmp(&y));
    }
    Err("table.sort can only order numbers or strings of one kind".to_string())
}

/// Host-callable comparison used by `table.sort` implementations.
pub fn std_cmp_vals<H: StdHost>(h: &H, a: &H::Val, b: &H::Val) -> Result<std::cmp::Ordering, String> {
    sort_cmp(h, a, b)
}

/// Call a std function. `argv` includes the receiver for method-form
/// calls. Errors are runtime panics (IR0604) with plain text.
pub fn call_std<H: StdHost>(h: &H, f: StdFn, argv: &[H::Val]) -> Result<H::Val, String> {
    use StdFn::*;
    let arg = |i: usize| argv.get(i);
    let want_str = |i: usize| -> Result<String, String> {
        let v = arg(i).ok_or_else(|| format!("missing argument {}", i + 1))?;
        h.as_str(v).ok_or_else(|| format!("argument {} must be a string", i + 1))
    };
    let want_int = |i: usize| -> Result<i64, String> {
        let v = arg(i).ok_or_else(|| format!("missing argument {}", i + 1))?;
        h.as_int(v).ok_or_else(|| format!("argument {} must be an int", i + 1))
    };
    let want_num = |i: usize| -> Result<f64, String> {
        let v = arg(i).ok_or_else(|| format!("missing argument {}", i + 1))?;
        h.as_float(v)
            .or_else(|| h.as_int(v).map(|i| i as f64))
            .ok_or_else(|| format!("argument {} must be a number", i + 1))
    };
    let want_arr = |i: usize| -> Result<&H::Val, String> {
        let v = arg(i).ok_or_else(|| format!("missing argument {}", i + 1))?;
        if h.array_len(v).is_some() {
            Ok(v)
        } else {
            Err(format!("argument {} must be an array", i + 1))
        }
    };

    match f {
        // ---------- string ----------
        StringLen => {
            let s = want_str(0)?;
            Ok(h.mk_int(s.chars().count() as i64))
        }
        // Stage 0: the lexer's view of a source file — one int per
        // Unicode code point, computed once, O(n)
        StringCodepoints => {
            let s = want_str(0)?;
            let items: Vec<H::Val> = s.chars().map(|c| h.mk_int(c as u32 as i64)).collect();
            Ok(h.mk_array(items))
        }
        StringSub => {
            let s = want_str(0)?;
            let from = want_int(1)?;
            let to = match arg(2) {
                Some(v) => {
                    if h.as_int(v).is_some() {
                        h.as_int(v)
                    } else if h.as_str(v).as_deref() == Some("") {
                        None // trailing "" means "to the end" (Lua habit)
                    } else {
                        return Err("argument 3 must be an int or empty".to_string());
                    }
                }
                None => None,
            };
            Ok(h.mk_str(cps_sub(&s, from, to)))
        }
        StringUpper => {
            let s = want_str(0)?;
            Ok(h.mk_str(s.to_uppercase()))
        }
        StringLower => {
            let s = want_str(0)?;
            Ok(h.mk_str(s.to_lowercase()))
        }
        StringRep => {
            let s = want_str(0)?;
            let n = want_int(1)?;
            if n < 0 {
                return Err("string.rep count cannot be negative".to_string());
            }
            if s.len() as i64 * n > 1_000_000 {
                return Err("string.rep result too large".to_string());
            }
            Ok(h.mk_str(s.repeat(n as usize)))
        }
        StringFind => {
            let s = want_str(0)?;
            let pat = want_str(1)?;
            if pat.is_empty() {
                return Ok(h.mk_int(1));
            }
            // code-point index of the first match (only the needle
            // is collected; the haystack walks in place)
            let needle: Vec<char> = pat.chars().collect();
            let hay: Vec<char> = s.chars().collect();
            if needle.len() > hay.len() {
                return Ok(h.mk_int(0));
            }
            for i in 0..=(hay.len() - needle.len()) {
                if hay[i..i + needle.len()] == needle[..] {
                    return Ok(h.mk_int(i as i64 + 1));
                }
            }
            Ok(h.mk_int(0))
        }
        StringFormat => {
            let fmt = want_str(0)?;
            let args: Vec<String> = argv.iter().skip(1).map(|v| h.show(v)).collect();
            Ok(h.mk_str(format_slots(&fmt, &args)?))
        }
        StringByte => {
            let s = want_str(0)?;
            let i = want_int(1)?;
            let n = s.chars().count() as i64;
            if i < 1 || i > n {
                return Err(format!(
                    "index {i} is out of range (this string has {n} character(s))"
                ));
            }
            let cp = s.chars().nth((i - 1) as usize).unwrap_or('\0') as u32;
            if cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp) {
                return Err("not a valid code point".to_string());
            }
            Ok(h.mk_int(cp as i64))
        }
        StringChar => {
            let mut out = String::new();
            for i in 0..argv.len() {
                let cp = want_int(i)?;
                if !(0..=0x10FFFF).contains(&cp) || (0xD800..=0xDFFF).contains(&cp) {
                    return Err(format!("string.char: {cp} is not a valid code point"));
                }
                out.push(char::from_u32(cp as u32).ok_or("not a valid code point")?);
            }
            Ok(h.mk_str(out))
        }
        StringStarts => {
            let s = want_str(0)?;
            let p = want_str(1)?;
            Ok(h.mk_bool(s.starts_with(&p)))
        }
        StringEnds => {
            let s = want_str(0)?;
            let p = want_str(1)?;
            Ok(h.mk_bool(s.ends_with(&p)))
        }
        StringTrim => {
            let s = want_str(0)?;
            Ok(h.mk_str(s.trim().to_string()))
        }
        StringSplit => {
            let s = want_str(0)?;
            let sep = want_str(1)?;
            let parts: Vec<H::Val> = if sep.is_empty() {
                // split into code points
                s.chars().map(|c| h.mk_str(c.to_string())).collect()
            } else {
                s.split(sep.as_str())
                    .map(|p| h.mk_str(p.to_string()))
                    .collect()
            };
            Ok(h.mk_array(parts))
        }

        // ---------- math ----------
        MathAbs => {
            let x = want_num(0)?;
            Ok(h.mk_float(x.abs()))
        }
        MathFloor => {
            let x = want_num(0)?;
            Ok(h.mk_float(x.floor()))
        }
        MathCeil => {
            let x = want_num(0)?;
            Ok(h.mk_float(x.ceil()))
        }
        MathSqrt => {
            let x = want_num(0)?;
            if x < 0.0 {
                return Err("math.sqrt of a negative number".to_string());
            }
            Ok(h.mk_float(x.sqrt()))
        }
        MathMin => {
            let mut m = want_num(0)?;
            for i in 1..argv.len() {
                let x = want_num(i)?;
                if x < m {
                    m = x;
                }
            }
            Ok(h.mk_float(m))
        }
        MathMax => {
            let mut m = want_num(0)?;
            for i in 1..argv.len() {
                let x = want_num(i)?;
                if x > m {
                    m = x;
                }
            }
            Ok(h.mk_float(m))
        }
        MathPow => {
            let b = want_num(0)?;
            let e = want_num(1)?;
            Ok(h.mk_float(b.powf(e)))
        }
        MathWrappingAdd => {
            let a = want_int(0)?;
            let b = want_int(1)?;
            Ok(h.mk_int(a.wrapping_add(b)))
        }
        MathWrappingSub => {
            let a = want_int(0)?;
            let b = want_int(1)?;
            Ok(h.mk_int(a.wrapping_sub(b)))
        }
        MathWrappingMul => {
            let a = want_int(0)?;
            let b = want_int(1)?;
            Ok(h.mk_int(a.wrapping_mul(b)))
        }
        MathCheckedAdd => {
            let a = want_int(0)?;
            let b = want_int(1)?;
            Ok(h.mk_opt_int(a.checked_add(b)))
        }
        MathCheckedSub => {
            let a = want_int(0)?;
            let b = want_int(1)?;
            Ok(h.mk_opt_int(a.checked_sub(b)))
        }
        MathCheckedMul => {
            let a = want_int(0)?;
            let b = want_int(1)?;
            Ok(h.mk_opt_int(a.checked_mul(b)))
        }
        MathSin => Ok(h.mk_float(want_num(0)?.sin())),
        MathCos => Ok(h.mk_float(want_num(0)?.cos())),
        MathTan => Ok(h.mk_float(want_num(0)?.tan())),
        MathRandom => {
            // math.random(n) → uniform int in 1..=n;
            // math.random(a, b) → uniform int in a..=b
            let (lo, hi) = if argv.len() >= 2 {
                (want_int(0)?, want_int(1)?)
            } else {
                (1, want_int(0)?)
            };
            if lo > hi {
                return Err(format!("math.random: empty range {lo}..{hi}"));
            }
            let span = (hi - lo + 1) as u64;
            let r = crate::stdexec::next_random(span);
            Ok(h.mk_int(lo + r as i64))
        }
        MathRandomSeed => {
            let s = want_int(0)?;
            crate::stdexec::seed_random(s);
            Ok(h.mk_nil())
        }

        // ---------- table ----------
        TableInsert => {
            let xs = want_arr(0)?;
            let v = arg(1).cloned().ok_or("missing value to insert")?;
            h.array_push(xs, v)?;
            Ok(h.mk_nil())
        }
        TableRemove => {
            let xs = want_arr(0)?;
            let i = want_int(1)?;
            h.array_remove(xs, i)
        }
        TableSort => {
            let xs = want_arr(0)?;
            h.array_sort(xs)?;
            Ok(h.mk_nil())
        }
        TableReverse => {
            let xs = want_arr(0)?;
            h.array_reverse(xs)?;
            Ok(h.mk_nil())
        }
        TableConcat => {
            let xs = want_arr(0)?;
            let sep = arg(1)
                .and_then(|v| h.as_str(v))
                .unwrap_or_default();
            let from = arg(2).and_then(|v| h.as_int(v)).unwrap_or(1);
            let items = h.as_array(xs).unwrap_or_default();
            let n = items.len() as i64;
            let from = from.clamp(1, n + 1);
            let parts: Vec<String> = items[(from - 1) as usize..]
                .iter()
                .map(|v| h.show(v))
                .collect();
            Ok(h.mk_str(parts.join(&sep)))
        }
        TableContains => {
            let xs = want_arr(0)?;
            let v = arg(1).cloned().ok_or("missing value to look for")?;
            let items = h.as_array(xs).unwrap_or_default();
            Ok(h.mk_bool(items.iter().any(|x| h.val_eq(x, &v))))
        }
        // map/filter are higher-order: hosts provide them (they need
        // to call back into Iridium functions)
        TableMap | TableFilter => Err("internal: map/filter are host-provided".to_string()),
        // ---------- io (Stage 0 bootstrap surface) ----------
        // Errors are values, not panics: read_file yields nil so the
        // caller decides what to do (SPEC §13 io).
        IoReadFile => {
            let path = want_str(0)?;
            match std::fs::read_to_string(&path) {
                Ok(s) => Ok(h.mk_str(s)),
                // any failure (missing, permission, directory,
                // not UTF-8, ...) is nil — no panic path
                Err(_) => Ok(h.mk_nil()),
            }
        }
        IoWriteFile => {
            let path = want_str(0)?;
            let text = want_str(1)?;
            // create-or-truncate, UTF-8; success is a bool so the
            // caller can branch without a panic path
            Ok(h.mk_bool(std::fs::write(&path, text.as_bytes()).is_ok()))
        }
        IoStderr => {
            let text = want_str(0)?;
            // raw write: NO newline is appended — the caller controls
            // formatting (documented SPEC §13 io)
            eprint!("{text}");
            Ok(h.mk_nil())
        }
        // os.args/os.exit are host state (process arguments, exit
        // unwinding) — each tier special-cases them before
        // dispatching here. Reaching this arm is a wiring bug.
        OsArgs | OsExit => Err("internal: os functions are host-provided".to_string()),
        // ---------- os (Stage 5, process services) ----------
        // These need no host state, so they live HERE — one
        // implementation shared by every tier (tree, MIR, native),
        // which is what makes them byte-identical everywhere.
        // os.run(cmd, args): spawn cmd with the argv array (NEVER a
        // shell string — no injection surface by construction; PATH
        // lookup like std::process). stdio is inherited: the child
        // writes to the parent's stdout/stderr directly. Errors are
        // values: nil when the child could not be spawned at all
        // (ENOENT, EACCES, ...); the exit code (int) on normal
        // termination; 128 + signal when the child died by signal.
        OsRun => {
            let cmd = want_str(0)?;
            let arr = want_arr(1)?;
            let items = h.as_array(arr).unwrap_or_default();
            let mut argv: Vec<String> = Vec::with_capacity(items.len());
            for (i, v) in items.iter().enumerate() {
                match h.as_str(v) {
                    Some(s) => argv.push(s),
                    None => {
                        return Err(format!(
                            "argument 2 must be an array of strings (element {} is not a string)",
                            i + 1
                        ))
                    }
                }
            }
            // flush the parent's buffered stdout so the child's
            // inherited-stdio output lands AFTER what the parent has
            // already printed (print flushes per line on every tier,
            // so this is belt-and-braces, but it keeps the ordering
            // guarantee in one place)
            {
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
            match std::process::Command::new(&cmd).args(&argv).status() {
                Ok(st) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        if let Some(sig) = st.signal() {
                            return Ok(h.mk_int(128 + sig as i64));
                        }
                    }
                    Ok(h.mk_int(st.code().unwrap_or(0) as i64))
                }
                // any spawn failure (ENOENT, EACCES, not executable)
                // is nil — the caller decides what to do
                Err(_) => Ok(h.mk_nil()),
            }
        }
        // os.getenv(name): the environment variable, nil when unset
        // (or not valid UTF-8 — indistinguishable, like io.read_file's
        // any-error-is-nil)
        OsGetenv => {
            let name = want_str(0)?;
            match std::env::var(&name) {
                Ok(v) => Ok(h.mk_str(v)),
                Err(_) => Ok(h.mk_nil()),
            }
        }
        // os.getpid(): the process id (unique temp names)
        OsGetpid => Ok(h.mk_int(std::process::id() as i64)),
        // os.remove(path): unlink the file; false on any failure
        // (missing, permission, a directory — directories are not
        // supported). io.write_file's errors-as-values style.
        OsRemove => {
            let path = want_str(0)?;
            Ok(h.mk_bool(std::fs::remove_file(&path).is_ok()))
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic PRNG (xorshift64*) — identical output on every tier,
// every platform. `math.random_seed(n)` reseeds; the default seed is
// fixed so programs are reproducible by default.
// ---------------------------------------------------------------------------
use std::cell::Cell;

thread_local! {
    static RNG_STATE: Cell<u64> = const { Cell::new(0x9E3779B97F4A7C15) };
}

/// Reseed the deterministic PRNG.
pub fn seed_random(seed: i64) {
    let s = seed as u64 ^ 0x2545F4914F6CDD1D;
    RNG_STATE.with(|c| c.set(if s == 0 { 0x9E3779B97F4A7C15 } else { s }));
}

/// Next uniform value in `0..span` (span > 0).
pub fn next_random(span: u64) -> u64 {
    let r = RNG_STATE.with(|c| {
        let mut x = c.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        c.set(x);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    });
    if span <= 1 {
        0
    } else {
        // scale without modulo bias for small spans
        ((r >> 11) as f64 / (1u64 << 53) as f64 * span as f64) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::parse_int_radix;

    /// Parity with the real `i64::from_str_radix` over a battery of
    /// shapes x radixes: the shared helper may never disagree with
    /// the std implementation it documents (F0's tonumber base form
    /// is pinned to it on every tier).
    #[test]
    fn parse_int_radix_matches_from_str_radix() {
        let inputs = [
            "",
            "+",
            "-",
            "0",
            "1",
            "+1",
            "-1",
            "10",
            "111",
            "ff",
            "FF",
            "fF",
            "zZ",
            "z",
            " 1",
            "1 ",
            "1\t",
            "0x10",
            "x10",
            "1_000",
            "9223372036854775807",
            "+9223372036854775807",
            "-9223372036854775807",
            "9223372036854775808",
            "+9223372036854775808",
            "-9223372036854775808",
            "9223372036854775809",
            "-9223372036854775809",
            "18446744073709551615",
            "-18446744073709551616",
            "007",
            "-007",
            "++1",
            "--1",
            "+-1",
            "1a",
            "a1",
            "123456789abcdefABCDEF",
            "1000000000000000000000000",
            "ー1",             // non-ASCII: a char from_str_radix rejects
            "1ー",
        ];
        for base in 2..=36 {
            for s in &inputs {
                let want = i64::from_str_radix(s, base).ok();
                let got = parse_int_radix(s, base as i64);
                assert_eq!(
                    got, want,
                    "parse_int_radix({s:?}, {base}) disagreed with i64::from_str_radix"
                );
            }
        }
    }

    /// The documented edges, pinned by name (the battery above covers
    /// them positionally; these make failures self-explaining).
    #[test]
    fn parse_int_radix_edges() {
        assert_eq!(parse_int_radix("-9223372036854775808", 10), Some(i64::MIN));
        assert_eq!(parse_int_radix("9223372036854775807", 10), Some(i64::MAX));
        assert_eq!(parse_int_radix("+9223372036854775808", 10), None);
        assert_eq!(parse_int_radix("ff", 16), Some(255));
        assert_eq!(parse_int_radix("FF", 16), Some(255));
        assert_eq!(parse_int_radix("777", 8), Some(511));
        assert_eq!(parse_int_radix("1010", 2), Some(10));
        assert_eq!(parse_int_radix("2", 2), None);
        assert_eq!(parse_int_radix(" 1", 10), None, "no whitespace trim");
        assert_eq!(parse_int_radix("1 ", 10), None, "no whitespace trim");
        // radix range: from_str_radix PANICS outside 2..=36; the
        // language returns nil instead
        for bad in [0, 1, -2, 37, 64, i64::MIN, i64::MAX] {
            assert_eq!(parse_int_radix("1", bad), None, "base {bad} must be nil");
        }
    }
}
