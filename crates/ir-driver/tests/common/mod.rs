//! Shared test helpers for the differential suites.
//!
//! The fuzz generators (deterministic PRNG, grammar soup, byte
//! mutation) live here so `fuzz_smoke.rs` (crash-only policy) and
//! `stage2.rs` (lexer differential) run the SAME generators over the
//! same shapes — Stage 2's corpus reuses them verbatim with its own
//! seeds.

/// xorshift64* — small, deterministic, no dependencies.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Random token soup from the Iridium grammar (keywords, operators,
/// literals, names) — exercises the parser's recovery paths.
pub fn random_program(rng: &mut Rng) -> String {
    const PIECES: &[&str] = &[
        "local", "function", "end", "if", "then", "else", "elseif", "while",
        "do", "for", "in", "return", "break", "continue", "drop", "type",
        "x", "y", "xs", "self", "print", "ipairs", "copy", "tostring",
        "0", "1", "42", "3.14", "0x1F", "1_000", "12.", "\"str\"", "'a'",
        "[[long", "]]", "--", "--[[", "--==[", "+", "-", "*", "/", "//",
        "%", "^", "..", "..=", "==", "~=", "<", ">", "<=", ">=", "=", "+=",
        "(", ")", "{", "}", "[", "]", ",", ";", ":", ".", "|", "?", "#",
        "and", "or", "not", "nil", "true", "false", "\n", "\n", " ", "\t",
        "é", "\u{1F600}", "\\", "function f(x, x)", "a.b:c()", "xs[",
    ];
    let n = rng.below(200);
    let mut out = String::new();
    for _ in 0..n {
        out.push_str(PIECES[rng.below(PIECES.len())]);
        out.push(' ');
    }
    out
}

/// Mutate a seed program at the byte level — exercises the lexer.
/// The result is lossy-converted to valid UTF-8 (the caller writes it
/// to a file every tier can read).
pub fn mutate(seed: &str, rng: &mut Rng) -> String {
    let mut bytes: Vec<u8> = seed.as_bytes().to_vec();
    for _ in 0..rng.below(8) + 1 {
        if bytes.is_empty() {
            break;
        }
        match rng.below(4) {
            0 => {
                let i = rng.below(bytes.len());
                bytes[i] = rng.next() as u8;
            }
            1 => {
                let i = rng.below(bytes.len());
                bytes.remove(i);
            }
            2 => {
                let i = rng.below(bytes.len() + 1);
                bytes.insert(i.min(bytes.len()), rng.next() as u8);
            }
            _ => {
                bytes.reverse();
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The mutation seed corpus (fuzz_smoke's, verbatim).
pub const SEED_CORPUS: &[&str] = &[
    "local x = 1\n",
    "function f(a, b) return a + b end\nprint(f(1, 2))\n",
    "local xs = { 1, 2, 3 }\nfor i, v in ipairs(xs) do print(v) end\n",
    "if x then\n",
    "local s = \"unterminated\n",
    "--[[ unclosed comment\n",
    "type T = A(x: int) | B\n",
    "local a = { 1 }\nlocal b = a\n",
    "function A:m() self.x = 1 end\n",
    "local t = {}\nt[#t + 1] = 1\n",
];
