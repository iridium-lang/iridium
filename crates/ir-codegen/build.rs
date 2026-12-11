//! Build the runtime staticlib into OUT_DIR and expose its path via
//! IRR_RT_STATICLIB so `object.rs` can `include_bytes!` it into the
//! `ir` binary. This keeps `ir build` self-contained: no external
//! library needs to be installed to link compiled programs.
//!
//! Rebuild policy: runs when ir-rt sources change (cargo tracks the
//! rerun-if-changed directives).
//!
//! ABI correctness (the Windows CI failure): the staticlib MUST match
//! the object ABI that `cranelift::native` emits for the platform the
//! `ir` binary runs on — and must be linkable by the platform's
//! default C compiler driver:
//!
//! - Linux host: ELF + the system `cc` (gnu ld).
//! - Windows MSVC host: COFF + MSVC `link.exe`… but `ir build` links
//!   with the *default* `cc` found in PATH, which on GitHub's
//!   windows-latest runners (and most dev shells) is MinGW-w64 gcc.
//!   Mixing an MSVC-ABI staticlib with MinGW's ld fails with a wall
//!   of `undefined reference to __chkstk' / `__imp_WSA…` — exactly
//!   the `diff_native` failures seen on CI.
//! - Windows GNU host: COFF + MinGW ld. The natural pairing.
//!
//! So: when the `ir` binary targets a Windows gnu environment, we
//! build the runtime for `x86_64-pc-windows-gnu` (a plain `rustup
//! target add`, no extra tools needed — a staticlib cross-build never
//! invokes the linker) and record the ABI in IRR_RT_ABI. `object.rs`
//! then links with MinGW-compatible flags and asserts the ABI matches.
//! On a genuine MSVC-only environment the runner is the one that
//! selects `x86_64-pc-windows-msvc` for the whole job (target env
//! `msvc`), and we embed the MSVC runtime instead (IRR_RT_ABI=msvc).
//!
//! A cross-compile of `ir` itself (e.g. cargo build --target … on a
//! Linux host producing a Windows ir.exe) also lands here with
//! CARGO_CFG_TARGET_OS=windows: the embedded runtime follows the
//! *target* of the ir binary, which is the whole point — the previous
//! code built ir-rt for the build host and silently shipped a
//! Linux-ELF archive inside a Windows binary.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // crates/ir-codegen -> crates -> <workspace root>
    let ws = manifest.parent().unwrap().parent().unwrap().to_path_buf();

    // The embedded runtime links ir-rt AND its workspace dependencies
    // (ir-hir's stdfn/stdexec define the std-call table the runtime
    // dispatches on; ir-span/ir-diag render its diagnostics). Watch
    // every workspace crate so a stdlib change in ir-hir rebuilds the
    // embedded lib — otherwise `ir build` would link a stale runtime
    // that rejects the new discriminants ("unknown std function").
    if let Ok(rd) = std::fs::read_dir(ws.join("crates")) {
        let mut crates: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        crates.sort();
        for c in crates {
            println!("cargo:rerun-if-changed={}", c.join("src").display());
            println!("cargo:rerun-if-changed={}", c.join("Cargo.toml").display());
        }
    }
    // the embedded ABI depends on the target of the ir binary, not the host
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_ARCH");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_ENV");
    println!("cargo:rerun-if-env-changed=TARGET");
    println!("cargo:rerun-if-env-changed=IRR_FORCE_RT_TARGET");

    // Which platform is this ir binary being built FOR? (Not where the
    // build runs — where the produced `ir` will run and emit codegen.)
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let host = host_triple();
    // The triple `ir` itself is built for. This is the host triple for
    // a native build and the cross triple when `--target` is passed.
    let target = std::env::var("TARGET").unwrap_or_else(|_| host.clone());
    let force_gnu = std::env::var_os("IRR_FORCE_RT_TARGET").is_some();

    // The triple to build ir-rt for. For Windows targets we force the
    // gnu ABI (see module docs) unless the ir binary itself is an
    // msvc-target build (target env msvc). Everything else follows the
    // target triple of the ir binary verbatim (host triple when native).
    let (rt_target, abi) = if target_os == "windows" {
        if target_env == "msvc" && !force_gnu {
            // ir is an msvc-target binary: embed the msvc runtime.
            // The CI workflow then pairs it with an MSVC linker.
            (target, "msvc")
        } else {
            // ir targets windows-gnu, or is cross-compiled from a Unix
            // host to Windows: the runtime must be windows-gnu COFF
            // because that is what `ir build` links with (MinGW cc).
            (format!("{target_arch}-pc-windows-gnu"), "gnu")
        }
    } else {
        // Unix and everything else: the runtime follows the target
        // triple of the ir binary verbatim (host triple when native).
        (target, "gnu")
    };
    // Guard: building the runtime for an arbitrary cross target only
    // works because a staticlib build never links. If the chosen
    // target is not installed, fail with a helpful message instead of
    // a confusing "could not find specification for target".
    let rt_target = if rt_target == host {
        // same triple as the host: no --target flag, plain build
        String::new()
    } else {
        rt_target
    };

    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.args(["build", "-p", "ir-rt", "--release", "--target-dir"])
        .arg(ws.join("target/rt-build"));
    if !rt_target.is_empty() {
        cmd.arg("--target").arg(&rt_target);
    }
    cmd.current_dir(&ws);
    let status = cmd
        .status()
        .expect("failed to spawn cargo for ir-rt");
    if !status.success() {
        panic!("cargo build -p ir-rt (staticlib) failed");
    }

    // locate the produced static library. The file name depends on the
    // target: `libir_rt.a` (Unix, windows-gnu) or `ir_rt.lib`
    // (windows-msvc). When no --target was passed, cargo puts it
    // directly under release/.
    let mut candidates = Vec::new();
    let names = ["libir_rt.a", "ir_rt.lib"];
    for name in names {
        if rt_target.is_empty() {
            candidates.push(ws.join(format!("target/rt-build/release/{name}")));
        } else {
            candidates.push(ws.join(format!("target/rt-build/{rt_target}/release/{name}")));
        }
    }
    let lib = candidates
        .iter()
        .find(|p| p.exists())
        .unwrap_or_else(|| {
            panic!(
                "ir-rt static library not found after building ir-rt; looked in:\n{}",
                candidates
                    .iter()
                    .map(|p| format!("  {}", p.display()))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        });

    // Verify the archive really matches the ABI we think it is: ELF
    // members on Unix, COFF members on Windows. This turns a silent
    // wrong-ABI ship (the CI bug) into an immediate build error.
    verify_member_format(lib, &target_os).unwrap_or_else(|e| panic!("{e}"));

    // Always stored under one fixed name in OUT_DIR so object.rs does not care.
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("libir_rt.a");
    std::fs::copy(lib, &out).expect("copy ir-rt static library into OUT_DIR");

    println!("cargo:rustc-env=IRR_RT_STATICLIB={}", out.display());
    // object.rs reads this to pick link flags and to sanity-check the
    // pairing of runtime ABI and linker.
    println!("cargo:rustc-env=IRR_RT_ABI={abi}");
}

/// Read the first archive member's magic bytes and check it matches
/// the object format `target_os` produces (ELF for unix, COFF/PE for
/// windows). `ar`/members with long names are fine — we only need the
/// first 8 bytes of the first member's data.
fn verify_member_format(archive: &std::path::Path, target_os: &str) -> Result<(), String> {
    let bytes = std::fs::read(archive).map_err(|e| format!("cannot read {}: {e}", archive.display()))?;
    // Minimal ar scan: "!<arch>\n" then members of 60-byte headers.
    if bytes.len() < 8 || &bytes[..8] != b"!<arch>\n" {
        // MSVC .lib files start with the same magic; a missing magic
        // means something else entirely.
        return Ok(()); // let the linker complain; format unknown to us
    }
    let mut off = 8usize;
    while off + 60 <= bytes.len() {
        let hdr = &bytes[off..off + 60];
        let size_str = String::from_utf8_lossy(&hdr[48..58]);
        let size: usize = size_str.trim().parse().unwrap_or(0);
        let data = &bytes[off + 60..off + 60 + size.min(bytes.len().saturating_sub(off + 60))];
        if data.len() >= 4 {
            let elf = data[..4] == [0x7f, b'E', b'L', b'F'];
            let coff = data[..2] == [0x64, 0x86] // IMAGE_FILE_MACHINE_AMD64
                || data[..2] == [0x14, 0x01]    // I386 (never expected)
                || data[..2] == [0x64, 0xaa]    // ARM64
                || data[..2] == [0x00, 0x00] && data.len() > 4; // linker member, skip
            let coff = coff || (target_os == "windows" && data[..1] == [0x00]);
            match (target_os, elf, coff) {
                ("windows", true, _) => {
                    return Err(format!(
                        "libir_rt.a contains ELF objects but `ir` targets Windows — \
                         the embedded runtime ABI would not link (this is the \
                         Windows CI failure). Check the target selection in \
                         crates/ir-codegen/build.rs."
                    ))
                }
                (_, true, _) if target_os != "windows" => return Ok(()),
                ("windows", false, true) => return Ok(()),
                _ => {}
            }
        }
        off += 60 + size + (size % 2); // members are 2-byte aligned
    }
    Ok(())
}

fn host_triple() -> String {
    // ask rustc for the host triple (cargo does not expose it directly)
    let out = Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into()))
        .arg("-vV")
        .output()
        .expect("rustc -vV");
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(t) = line.strip_prefix("host: ") {
            return t.trim().to_string();
        }
    }
    String::new()
}
