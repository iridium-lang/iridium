//! Object-file production and linking (Phase 5).
//!
//! `build_object` compiles a checked [`MirProgram`] into a native
//! object (ELF/COFF, whichever `cranelift::native` picks for the
//! host) via `cranelift-object`'s `ObjectModule`; `link` turns it
//! into a standalone executable with the system compiler driver:
//!
//! - the generated object (`prog.o`),
//! - the runtime static library `libir_rt.a` (embedded in the `ir`
//!   binary at build time and materialized next to the output),
//! - the system libc and, per platform, the import libraries the
//!   Rust runtime inside `libir_rt.a` needs.
//!
//! Link commands are platform-specific (see [`link`]): on Unix the
//! default `cc` with `-lm -lpthread`; on Windows a MinGW-compatible
//! driver (`gcc`/`clang`, found via `IRR_CC`, `cc`, `gcc`, `clang`,
//! `cc.exe`, …) with the import libraries Rust's std requires
//! (`ws2_32 ntdll userenv synchronization bcrypt` and friends) —
//! omitting them is what produced the wall of `undefined reference
//! to __imp_WSA…` on Windows CI. `IRR_CC` overrides the driver on
//! every platform.

use crate::compile::{compile_program, CodegenOptions};
use cranelift::codegen::settings::{self, Configurable};
use ir_mir::MirProgram;
use std::io::Write;

/// Where the artifacts land.
pub struct BuildPaths {
    /// Final executable.
    pub exe: std::path::PathBuf,
    /// Kept object file (for `--emit=obj` / debugging).
    pub obj: std::path::PathBuf,
}

/// Compile `mir` + `source` to an object file at `obj_path`.
pub fn build_object(
    mir: &MirProgram,
    source: &str,
    obj_path: &std::path::Path,
    release: bool,
) -> Result<(), String> {
    // ISA settings: opt_level by profile; deterministic code.
    let mut flags = settings::builder();
    flags
        .set("opt_level", if release { "speed" } else { "none" })
        .map_err(|e| e.to_string())?;
    // bounds/overflow checks are explicit calls in our MIR lowering —
    // they are never optimized away by the backend; that is the
    // checked semantics, kept in both profiles (SPEC §8.1).
    let isa_builder = cranelift::native::builder()
        .map_err(|e| format!("native target not supported: {e}"))?;
    let isa = isa_builder
        .finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())?;

    let builder = cranelift_object::ObjectBuilder::new(
        isa,
        "iridium",
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| format!("object builder failed: {e}"))?;
    let mut module = cranelift_object::ObjectModule::new(builder);
    let _sites = compile_program(&mut module, mir, source, &CodegenOptions { release });

    let obj = module
        .finish()
        .emit()
        .map_err(|e| format!("object emission failed: {e}"))?;
    let mut f = std::fs::File::create(obj_path).map_err(|e| e.to_string())?;
    f.write_all(&obj).map_err(|e| e.to_string())?;
    Ok(())
}

/// Materialize `libir_rt.a` next to the output (embedded at `ir`
/// build time via include_bytes! of the workspace's staticlib), then
/// link: `cc prog.o libir_rt.a <platform libs> -o exe`.
///
/// # Platform notes
///
/// **Unix**: `cc obj rt.a -lm -lpthread -o exe` as before.
///
/// **Windows**: the embedded runtime is a MinGW-COFF staticlib (see
/// `build.rs`), so it must be linked by a MinGW-capable driver. The
/// libraries Rust's std needs are passed explicitly because ld only
/// pulls what the *compiler driver* knows about, and `gcc` does not
/// know Rust's import set:
///
/// - `ws2_32` — Winsock 2 (`__imp_WSA*`, `__imp_*socket`, …)
/// - `ntdll` — NT API used by newer std (`RtlNtStatusToDosError`,
///   `NtReadFile`, …)
/// - `userenv` — `GetUserProfileDirectoryW`
/// - `synchronization` — `WaitOnAddress`/`WakeByAddress*`
/// - `bcrypt` / `bcryptprimitives` — `ProcessPrng`
/// - `advapi32`, `dbghelp` — backtrace machinery (loaded lazily, but
///   harmless to link; absent libs on older mingw are skipped below)
///
/// Symbol-ABI guard: if the runtime were MSVC-COFF (`__chkstk`,
/// `??_7type_info…`) and the linker MinGW, linking would fail with
/// hundreds of confusing undefined references — we detect the known
/// MSVC-only spellings in the archive and refuse with a pointer to
/// the cause instead.
pub fn link(obj_path: &std::path::Path, exe_path: &std::path::Path) -> Result<(), String> {
    let dir = exe_path
        .parent()
        .ok_or_else(|| "output has no parent dir".to_string())?
        .to_path_buf();

    // libir_rt.a: embedded in the ir binary (built by build.rs). Written
    // to a temp path next to the output.
    // Unique per-link runtime static library path: concurrent `ir
    // build`s (e.g. the differential suite) must not race on one
    // libir_rt.a. The .a is identical every time; only the name is
    // unique (pid + output name).
    let stem = exe_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "out".into());
    let rt_a = dir.join(format!(".libir_rt_{}_{stem}.a", std::process::id()));
    let rt_bytes: &[u8] = include_bytes!(env!("IRR_RT_STATICLIB"));
    std::fs::write(&rt_a, rt_bytes)
        .map_err(|e| format!("cannot write {}: {e}", rt_a.display()))?;

    let is_windows = cfg!(windows);
    if is_windows {
        guard_msvc_rt_on_mingw(rt_bytes)?;
    }

    let out = if is_windows {
        link_windows(obj_path, &rt_a, exe_path)?
    } else {
        link_unix(obj_path, &rt_a, exe_path)?
    };
    // keep the .a for inspection? remove to keep the tree clean
    let _ = std::fs::remove_file(&rt_a);
    let _ = out;
    Ok(())
}

/// The classic Unix link: default `cc`, libm/libpthread.
fn link_unix(
    obj_path: &std::path::Path,
    rt_a: &std::path::Path,
    exe_path: &std::path::Path,
) -> Result<std::process::Output, String> {
    let cc = std::env::var("IRR_CC").unwrap_or_else(|_| "cc".to_string());
    let out = std::process::Command::new(&cc)
        .arg(obj_path)
        .arg(rt_a)
        .arg("-lm")
        .arg("-lpthread")
        .arg("-o")
        .arg(exe_path)
        .output()
        .map_err(|e| format!("failed to run {cc}: {e}"))?;
    check_link(&cc, out)
}

/// Windows link: find a MinGW-compatible driver and pass the import
/// libraries Rust's staticlib needs (the set rustc itself uses for
/// the `*-pc-windows-gnu` targets, cf. `rustc --print native-static-libs`).
fn link_windows(
    obj_path: &std::path::Path,
    rt_a: &std::path::Path,
    exe_path: &std::path::Path,
) -> Result<std::process::Output, String> {
    // Candidate drivers in preference order. `IRR_CC` always wins.
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(v) = std::env::var("IRR_CC") {
        candidates.push(v);
    } else {
        // `cc` first (what the old code used), then explicit MinGW
        // names; PATH lookup handles .exe resolution on Windows.
        candidates.extend(
            ["cc", "gcc", "clang", "cc.exe", "gcc.exe", "clang.exe"]
                .iter()
                .map(|s| s.to_string()),
        );
    }

    // Import libraries for Rust's std inside libir_rt.a. Order matters
    // (ld is single-pass over archives by default): object first, then
    // the runtime, then system libs. `-ldbghelp` may not exist on very
    // old mingw-w64 installs; probe-omit it rather than fail the link.
    let mut libs: Vec<&str> = vec![
        "ws2_32", "ntdll", "userenv", "synchronization", "bcrypt", "advapi32", "kernel32",
    ];

    let mut last_err: Option<String> = None;
    for cc in &candidates {
        // Full attempt with all libs. On ENOENT (driver not found),
        // fall through to the next candidate.
        let mut cmd = std::process::Command::new(cc);
        cmd.arg(obj_path).arg(rt_a);
        for l in &libs {
            cmd.arg(format!("-l{l}"));
        }
        cmd.arg("-o").arg(exe_path);
        let out = match cmd.output() {
            Ok(o) => o,
            Err(e) => {
                last_err = Some(format!("{cc}: {e}"));
                continue;
            }
        };
        if out.status.success() {
            return Ok(out);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        // Old mingw without libsynchronization.a etc: retry without
        // the optional ones.
        if stderr.contains("unable to find library") {
            let mut reduced = libs.clone();
            reduced.retain(|l| !matches!(*l, "synchronization" | "bcrypt" | "advapi32"));
            if reduced.len() != libs.len() {
                libs = reduced;
                let mut cmd = std::process::Command::new(cc);
                cmd.arg(obj_path).arg(rt_a);
                for l in &libs {
                    cmd.arg(format!("-l{l}"));
                }
                cmd.arg("-o").arg(exe_path);
                if let Ok(out2) = cmd.output() {
                    if out2.status.success() {
                        return Ok(out2);
                    }
                    return check_link(cc, out2);
                }
            }
        }
        // Real link error (undefined refs etc.): report against this
        // driver and stop — trying more drivers would only hide it.
        return check_link(cc, out);
    }
    Err(match last_err {
        Some(e) => format!(
            "no usable C linker found for Windows (tried: {}); last error: {e}\n\
             hint: install mingw-w64 (e.g. `choco install mingw` or MSYS2 `pacman -S mingw-w64-x86_64-gcc`), \
             or set IRR_CC to a MinGW-compatible driver",
            candidates.join(", ")
        ),
        None => "no usable C linker found for Windows".to_string(),
    })
}

/// Turn a non-zero link exit into a compact error, prefixing the
/// driver name so multi-candidate failures stay attributable.
fn check_link(cc: &str, out: std::process::Output) -> Result<std::process::Output, String> {
    if out.status.success() {
        return Ok(out);
    }
    Err(format!(
        "link failed ({cc}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    ))
}

/// If the embedded runtime is an MSVC-ABI archive but we are about to
/// link with a MinGW driver, every MSVC-specific symbol (`__chkstk`,
/// `??_7type_info@@6B@`, `__std_*` …) would be undefined. Scan the
/// archive for the tell-tale spellings and fail with a clear cause.
fn guard_msvc_rt_on_mingw(rt: &[u8]) -> Result<(), String> {
    // Cheap scan over the raw archive bytes for MSVC-mangled names.
    // (Names appear in the archive symbol table / member strings; a
    // false negative only degrades to the old confusing ld error, and
    // a false positive is impossible for MinGW archives which never
    // contain `??_` MSVC C++ spellings or `__chkstk`.)
    let hay = rt;
    // NUL-terminated: MSVC's exact symbol is `__chkstk`, while MinGW's
    // stack probe is `___chkstk_ms` — a bare substring search would
    // false-positive on the latter.
    let msvc_marks: [&[u8]; 3] = [
        b"__chkstk\x00",
        b"??_7type_info",
        b"__std_terminate",
    ];
    for mark in msvc_marks {
        if find_sub(hay, mark).is_some() {
            return Err(format!(
                "the embedded runtime archive is MSVC-ABI but `ir build` on Windows links \
                 with a MinGW driver; these can never link (undefined __chkstk/__imp_* \
                 errors). Rebuild the `ir` binary so build.rs embeds the \
                 x86_64-pc-windows-gnu runtime (see crates/ir-codegen/build.rs)."
            ));
        }
    }
    Ok(())
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Full pipeline: object + link. Returns the paths.
pub fn build(
    mir: &MirProgram,
    source: &str,
    out_dir: &std::path::Path,
    name: &str,
    release: bool,
) -> Result<BuildPaths, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let obj = out_dir.join(format!("{name}.o"));
    let exe = out_dir.join(name);
    build_object(mir, source, &obj, release)?;
    link(&obj, &exe)?;
    Ok(BuildPaths { exe, obj })
}
