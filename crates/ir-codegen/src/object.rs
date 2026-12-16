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
//! built-in ELF linker (`crate::link`) first, then the `cc` driver
//! with `-lm -lpthread`, falling back to a direct `ld` invocation
//! when no C compiler driver is installed (see `link_unix`); on
//! Windows a MinGW-compatible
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
    // Stack probes: required on Windows, where the stack only grows one
    // guard page at a time — a frame larger than a page that skips the
    // guard faults with ACCESS_VIOLATION (the self-hosted analyzer's
    // big-frame functions crashed exactly this way, at any call depth
    // and with 64MiB/512MiB stack reserves). The inline strategy emits
    // no external `__cranelift_probestack` symbol to link, and is
    // harmless on ELF platforms.
    flags
        .set("enable_probestack", "true")
        .map_err(|e| e.to_string())?;
    flags
        .set("probestack_strategy", "inline")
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

    if is_windows {
        let _ = link_windows(obj_path, &rt_a, exe_path)?;
    } else if std::env::var("IRR_CC").is_ok() {
        // Explicit driver override: honour it exactly as before.
        let _ = link_unix(obj_path, &rt_a, exe_path)?;
    } else {
        // Self-contained first: the built-in ELF linker needs no
        // external tool. Anything outside its scope falls back to
        // the system compiler driver / `ld` path in `link_unix`.
        match crate::link::link_elf(obj_path, &rt_a, exe_path) {
            Ok(()) => {}
            Err(_) => {
                let _ = link_unix(obj_path, &rt_a, exe_path)?;
            }
        }
    }
    // keep the .a for inspection? remove to keep the tree clean
    let _ = std::fs::remove_file(&rt_a);
    Ok(())
}

/// The classic Unix link: `cc` (or `gcc`/`clang`), libm/libpthread.
///
/// When no C compiler driver is installed at all (every candidate
/// fails to spawn), fall back to invoking the system linker `ld`
/// directly — see [`link_unix_via_ld`]. That keeps `ir build`
/// working on minimal systems that have binutils and the C library
/// startup files but no compiler driver. An explicit `IRR_CC` is
/// always honoured as-is (no fallback), so a typo'd override still
/// errors the way it did before.
fn link_unix(
    obj_path: &std::path::Path,
    rt_a: &std::path::Path,
    exe_path: &std::path::Path,
) -> Result<std::process::Output, String> {
    let explicit = std::env::var("IRR_CC").ok();
    let drivers: Vec<String> = match &explicit {
        Some(v) => vec![v.clone()],
        None => vec![
            "cc".to_string(),
            "gcc".to_string(),
            "clang".to_string(),
        ],
    };
    for cc in &drivers {
        let out = std::process::Command::new(cc)
            .arg(obj_path)
            .arg(rt_a)
            .arg("-lm")
            .arg("-lpthread")
            .arg("-o")
            .arg(exe_path)
            .output();
        match out {
            Ok(out) => return check_link(cc, out),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && explicit.is_none() => {
                continue;
            }
            Err(e) => return Err(format!("failed to run {cc}: {e}")),
        }
    }
    let tried = drivers.join(", ");
    match link_unix_via_ld(obj_path, rt_a, exe_path) {
        Ok(out) => check_link("ld", out),
        Err(e) => Err(format!(
            "no usable C compiler driver found (tried: {tried}); \
             the direct `ld` fallback also failed: {e}"
        )),
    }
}

/// Link with `ld` directly, replicating what a `cc` driver would add:
/// the C startup objects (`crt1.o`/`crti.o`/`crtn.o`, which provide
/// `_start`), the dynamic linker interpreter, `-lc`, and the unwind
/// library the Rust runtime archive needs (`libgcc_s`, passed by path
/// when the `.so.1` is present because the `libgcc_s.so` linker-name
/// symlink only exists with a full compiler install).
fn link_unix_via_ld(
    obj_path: &std::path::Path,
    rt_a: &std::path::Path,
    exe_path: &std::path::Path,
) -> Result<std::process::Output, String> {
    use std::path::{Path, PathBuf};
    let crt_dirs = [
        "/usr/lib",
        "/usr/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ];
    let mut crt: Option<(PathBuf, PathBuf, PathBuf)> = None;
    for d in crt_dirs {
        let a = Path::new(d).join("crt1.o");
        let b = Path::new(d).join("crti.o");
        let c = Path::new(d).join("crtn.o");
        if a.is_file() && b.is_file() && c.is_file() {
            crt = Some((a, b, c));
            break;
        }
    }
    let (crt1, crti, crtn) = crt.ok_or_else(|| {
        "C startup objects (crt1.o/crti.o/crtn.o) not found under /usr/lib; \
         install the C library development files"
            .to_string()
    })?;
    let interp_candidates = [
        "/lib64/ld-linux-x86-64.so.2",
        "/usr/lib64/ld-linux-x86-64.so.2",
        "/usr/lib/ld-linux-x86-64.so.2",
        "/lib/ld-linux-aarch64.so.1",
        "/usr/lib/ld-linux-aarch64.so.1",
    ];
    let interp = interp_candidates
        .iter()
        .copied()
        .find(|p| Path::new(p).exists())
        .ok_or_else(|| "dynamic linker (ld-linux) not found".to_string())?;
    let gcc_s_candidates = [
        "/usr/lib/libgcc_s.so.1",
        "/usr/lib64/libgcc_s.so.1",
        "/usr/lib/x86_64-linux-gnu/libgcc_s.so.1",
        "/usr/lib/aarch64-linux-gnu/libgcc_s.so.1",
    ];
    let mut cmd = std::process::Command::new("ld");
    cmd.arg("-dynamic-linker")
        .arg(interp)
        .arg(&crt1)
        .arg(&crti)
        .arg(obj_path)
        .arg(rt_a)
        .arg("-o")
        .arg(exe_path)
        .arg("-lm")
        .arg("-lpthread")
        .arg("-lc");
    match gcc_s_candidates
        .iter()
        .copied()
        .find(|p| Path::new(p).is_file())
    {
        Some(p) => {
            cmd.arg(p);
        }
        None => {
            cmd.arg("-lgcc_s");
        }
    }
    cmd.arg(&crtn);
    cmd.output()
        .map_err(|e| format!("failed to run ld: {e}"))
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
