use std::{
    env,
    error::Error,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

type BuildResult<T = ()> = Result<T, Box<dyn Error>>;

const FEATURES: &[(&str, &str)] = &[
    ("ENABLE_RPMPKG", "LIBSOLVEXT_FEATURE_RPMPKG"),
    ("ENABLE_DEBIAN", "LIBSOLVEXT_FEATURE_DEBIAN"),
    ("ENABLE_ARCHREPO", "LIBSOLVEXT_FEATURE_ARCHREPO"),
    ("ENABLE_APK", "LIBSOLVEXT_FEATURE_APK"),
    ("ENABLE_COMPLEX_DEPS", "LIBSOLV_FEATURE_COMPLEX_DEPS"),
    ("MULTI_SEMANTICS", "LIBSOLV_FEATURE_MULTI_SEMANTICS"),
    (
        "ENABLE_ZLIB_COMPRESSION",
        "LIBSOLVEXT_FEATURE_ZLIB_COMPRESSION",
    ),
    (
        "ENABLE_LZMA_COMPRESSION",
        "LIBSOLVEXT_FEATURE_LZMA_COMPRESSION",
    ),
    (
        "ENABLE_ZSTD_COMPRESSION",
        "LIBSOLVEXT_FEATURE_ZSTD_COMPRESSION",
    ),
];

fn main() -> BuildResult {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/libsolv/libsolv");
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("Cargo did not set OUT_DIR")?);
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=UBS_SOLV_SANITIZE");
    println!("cargo:rustc-check-cfg=cfg(miri)");

    let wrappers = out.join("solv_inline.c");
    // pool.h includes the generated public solvversion.h. Use the upstream
    // template without configuring a C compiler, including under Miri.
    configure_version_header(&source, &out)?;
    generate_bindings(&source, &out, &wrappers)?;
    if env::var_os("CARGO_CFG_MIRI").is_some() {
        return Ok(());
    }

    let sanitizer = env::var("UBS_SOLV_SANITIZE").unwrap_or_default();
    let mut cc = cc::Build::new();
    let mut cmake = cmake::Config::new(&source);
    if !sanitizer.is_empty() {
        let flag = format!("-fsanitize={sanitizer}");
        let mut flags = vec![flag.as_str(), "-fno-sanitize-recover=all"];
        if sanitizer.split(',').any(|kind| kind == "undefined") {
            // Upstream libsolv relies on two's-complement wraparound in
            // repopack.h:data_read_u64 (dp[0] << 28 on 5-byte integers) and
            // repodata.c schema hashing (signed int h = h * 7 + *sp++), and
            // unaligned reads in md5.c on little-endian architectures.
            flags.push("-fno-sanitize=shift-base,signed-integer-overflow,alignment");
        }
        for flag in flags {
            cmake.cflag(flag);
            cc.flag(flag);
        }
    }

    // Like the vendored library, compile the public-header wrappers for Cargo's
    // target and use 64-bit file offsets on 32-bit libc targets.
    cc.include(source.join("src"))
        .include(source.join("ext"))
        .include(&out)
        .define("_FILE_OFFSET_BITS", "64")
        .define("_GNU_SOURCE", "1")
        .file(wrappers)
        .try_compile("ubs_libsolv_inline")?;

    build_libsolv(cmake, &out)?;
    link_sanitizer(&cc, &sanitizer)
}

fn configure_version_header(source: &Path, out: &Path) -> BuildResult {
    let script = out.join("solvversion.cmake");
    fs::write(
        &script,
        r#"
include("${SOLV_SOURCE}/VERSION.cmake")
set(VERSION "${LIBSOLV_MAJOR}.${LIBSOLV_MINOR}.${LIBSOLV_PATCH}")
configure_file("${SOLV_SOURCE}/src/solvversion.h.in" "${SOLV_OUT}/solvversion.h" @ONLY)
"#,
    )?;
    println!("cargo:rerun-if-env-changed=CMAKE");
    let mut cmake = Command::new(env::var_os("CMAKE").unwrap_or_else(|| "cmake".into()));
    cmake.arg(format!("-DSOLV_SOURCE={}", source.display()));
    cmake.arg(format!("-DSOLV_OUT={}", out.display()));
    for (_, feature) in FEATURES {
        cmake.arg(format!("-D{feature}=ON"));
    }
    if !cmake.arg("-P").arg(script).status()?.success() {
        return Err("CMake could not configure solvversion.h for bindgen".into());
    }
    Ok(())
}

fn generate_bindings(source: &Path, out: &Path, wrappers: &Path) -> BuildResult {
    // Use the installed libsolv headers and libc's stream/allocator APIs.
    let headers = "\
        #include <stdio.h>\n\
        #include <stdlib.h>\n\
        #include <evr.h>\n\
        #include <repo.h>\n\
        #include <repo_solv.h>\n\
        #include <repo_write.h>\n\
        #include <repo_rpmdb.h>\n\
        #include <repo_deb.h>\n\
        #include <repo_arch.h>\n\
        #include <repo_apk.h>\n\
        #include <solv_xfopen.h>\n\
        #include <testcase.h>\n\
        #include <util.h>\n";
    let header = out.join("ubs_libsolv.h");
    // The generated C wrappers also include this header.
    fs::write(&header, headers)?;

    // Bindgen takes Cargo's target and per-target BINDGEN_EXTRA_CLANG_ARGS
    // (e.g. a cross sysroot), rather than binding the host's C ABI.
    bindgen::builder()
        .header(header.to_string_lossy())
        .clang_arg(format!("-I{}", source.join("src").display()))
        .clang_arg(format!("-I{}", source.join("ext").display()))
        .clang_arg(format!("-I{}", out.display()))
        .clang_arg("-D_FILE_OFFSET_BITS=64")
        .clang_arg("-D_GNU_SOURCE=1")
        .parse_callbacks(Box::new(
            bindgen::CargoCallbacks::new().rerun_on_header_files(false),
        ))
        .allowlist_type("solv_knownid")
        .opaque_type("_IO_FILE|__sFILE|_iobuf")
        .allowlist_function("pool_(create|free|setdisttype|str2id|id2str|evrcmp_str|errstr)")
        .allowlist_function(
            "pool_(createwhatprovides|freewhatprovides|whatprovides|id2repo|id2solvable)",
        )
        .allowlist_function("map_(init|free|grow|set|clr)")
        .allowlist_function("testcase_(str2dep|dep2str)")
        .allowlist_function(
            "repo_(create|free|add_solvable|free_solvable|add_repodata|id2repodata|internalize)",
        )
        .allowlist_function("repo_lookup_(type|str|num|id|bin_checksum)")
        .allowlist_function("repodata_(internalize|free|set_(str|num|id|bin_checksum))")
        .allowlist_function("repodata_lookup_(type|str|num|id|bin_checksum)")
        .allowlist_function("solvable_(set_id|add_deparray|lookup_(deparray|location|sourcepkg))")
        .allowlist_function("queue_(init|free)")
        .allowlist_function("repo_(write|add_(solv|rpm|deb|arch_pkg|apk_pkg))")
        .allowlist_function("solv_(xfopen_buf|free)")
        .allowlist_function("fclose|fflush|ferror|open_memstream|free")
        .allowlist_var("DISTTYPE_(RPM|DEB|ARCH|APK)|EVRCMP_COMPARE|SYSTEMSOLVABLE|REL_.*")
        .allowlist_var("RPM_ADD_(WITH_(PKGID|HDRID)|NO_(FILELIST|RPMLIBREQS))")
        .allowlist_var("(DEBS|ARCH)_ADD_WITH_PKGID|APK_ADD_WITH_(PKGID|HDRID)")
        .allowlist_var("SOLVID_META|SOLV_ADD_NO_STUBS")
        .prepend_enum_name(false)
        .derive_copy(false)
        .derive_debug(false)
        .rust_edition(bindgen::RustEdition::Edition2024)
        .wrap_static_fns(true)
        .wrap_static_fns_path(wrappers)
        .wrap_static_fns_suffix("_ubs_libsolv")
        .generate()?
        .write_to_file(out.join("bindings.rs"))?;
    Ok(())
}

fn build_libsolv(mut cmake: cmake::Config, out: &Path) -> BuildResult {
    cmake.define("DISABLE_SHARED", "ON");
    for (option, _) in FEATURES {
        cmake.define(option, "ON");
    }
    // Bypass both platform qsort_r probes so util.c uses its bundled sort.
    cmake.define("HAVE_QSORT_R", "OFF");
    cmake.define("HAVE___QSORT_R", "OFF");
    let archives = out.join("solv-archives");
    // A generator expression suppresses the implicit configuration-specific
    // suffix of multi-config generators.
    cmake.define(
        "CMAKE_ARCHIVE_OUTPUT_DIRECTORY",
        format!("$<1:{}>", archives.display()),
    );
    // The static libsolvext target does not depend on libsolv in upstream
    // CMake; request both without building tools, bindings or documentation.
    let build = cmake.build_target("libsolv").build().join("build");
    cmake
        .always_configure(false)
        .build_target("libsolvext")
        .build();

    println!("cargo:rustc-link-search=native={}", archives.display());
    println!("cargo:rustc-link-lib=static=solvext");
    println!("cargo:rustc-link-lib=static=solv");

    // Static libsolvext does not carry its link dependencies. Take the
    // compression libraries from the target CMake configuration so they
    // match the headers CMake found, including target sysroots and prefixes.
    let cache = fs::read_to_string(build.join("CMakeCache.txt"))?;
    let zlib_keys = if cmake.get_profile() == "Debug" {
        ["ZLIB_LIBRARY", "ZLIB_LIBRARY_DEBUG", "ZLIB_LIBRARY_RELEASE"]
    } else {
        ["ZLIB_LIBRARY", "ZLIB_LIBRARY_RELEASE", "ZLIB_LIBRARY_DEBUG"]
    };
    for keys in [&zlib_keys[..], &["LZMA_LIBRARY"], &["ZSTD_LIBRARY"]] {
        let library = keys
            .iter()
            .find_map(|key| cmake_cache_value(&cache, key))
            .ok_or_else(|| format!("target CMake did not find {}", keys[0]))?;
        link_library(Path::new(library))?;
    }
    Ok(())
}

fn cmake_cache_value<'a>(cache: &'a str, wanted: &str) -> Option<&'a str> {
    cache.lines().find_map(|line| {
        let (entry, value) = line.split_once('=')?;
        let (name, _) = entry.split_once(':')?;
        (name == wanted && !value.is_empty() && !value.ends_with("-NOTFOUND")).then_some(value)
    })
}

fn link_library(path: &Path) -> BuildResult {
    let dir = path.parent().ok_or("expected a native library path")?;
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or("expected a UTF-8 native library filename")?;
    let kind = if name.ends_with(".a") && !name.ends_with(".dll.a") {
        "static"
    } else {
        "dylib"
    };
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib={kind}:+verbatim={name}");
    Ok(())
}

fn link_sanitizer(cc: &cc::Build, sanitizer: &str) -> BuildResult {
    if sanitizer.is_empty() {
        return Ok(());
    }

    if sanitizer.split(',').any(|kind| kind == "address") {
        // Rust must own the process-wide ASan runtime. LLVM's ASan runtime
        // includes the UBSan handlers needed by C; don't link a second copy.
        let rustflags = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
        if !rustflags.split('\x1f').any(|flag| {
            flag.trim_start_matches("-Z")
                .trim_start()
                .strip_prefix("sanitizer=")
                .is_some_and(|list| list.split(',').any(|kind| kind == "address"))
        }) {
            return Err("UBS_SOLV_SANITIZE=address requires Rust -Zsanitizer=address".into());
        }
    } else if sanitizer.split(',').any(|kind| kind == "undefined") {
        let compiler = cc.try_get_compiler()?;
        let name = if compiler.is_like_clang() {
            let arch = env::var("CARGO_CFG_TARGET_ARCH")?;
            format!("libclang_rt.ubsan_standalone-{arch}.a")
        } else {
            "libubsan.so".to_owned()
        };
        let output = compiler
            .to_command()
            .arg(format!("-print-file-name={name}"))
            .output()?;
        let path = Path::new(str::from_utf8(&output.stdout)?.trim());
        if !output.status.success() || !path.is_file() {
            return Err(format!("target C compiler did not find UBSan runtime {name}").into());
        }
        link_library(path)?;
    }
    Ok(())
}
