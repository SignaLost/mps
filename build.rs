use std::path::PathBuf;
use std::process::Command;

fn main() {
    // Luau's C functions have the same names as Lua's (lua_getfield, lua_pcall, ...).
    // libmpv calls Lua's for mpv's own scripts; if the executable exported Luau's under
    // those names, libmpv would end up calling Luau with Lua's data and crash. Symbols
    // from static libraries (Luau among them) stay private to the executable.
    println!("cargo:rustc-link-arg-bins=-Wl,--exclude-libs,ALL");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");

    subtitles();
    qt_prompt();
}

/// The subtitles layer's C parts (src/subs/*.c), against the installed libass and FFmpeg:
/// the ones libmpv itself uses. And fontconfig, which libass uses (src/ui/fontconfig.rs).
fn subtitles() {
    println!("cargo:rerun-if-changed=src/subs/ass.c");
    println!("cargo:rerun-if-changed=src/subs/pics.c");
    println!("cargo:rerun-if-changed=src/media/read.c");
    let libs = ["libass", "libavformat", "libavcodec", "libswscale", "libswresample", "libavutil", "fontconfig"];
    // the oldest that have what the C parts use (FFmpeg's doc/APIchanges, libass's history); nothing
    // is put in place of what an older one lacks
    for (lib, least, release, what) in [
        ("libswscale", "8.10.100", " (FFmpeg 8.0)", "SwsContext's own fields (read.c)"),
        ("libavcodec", "60.30.100", " (FFmpeg 6.1)", "AVCodecParameters.coded_side_data (read.c)"),
        ("libavutil", "57.42.100", " (FFmpeg 6.0)", "av_dict_iterate (read.c)"),
        ("libass", "0.17.4", "", "ASS_OVERRIDE_BIT_BLUR (ass.c)"),
    ] {
        let ok = Command::new("pkg-config").arg(format!("--atleast-version={least}")).arg(lib).status().expect("running pkg-config");
        if !ok.success() {
            let found = Command::new("pkg-config").args(["--modversion", lib]).output().ok().filter(|o| o.status.success());
            let found = found.map_or("none".into(), |o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            eprintln!("mps needs {lib} {least} or newer{release}, for {what}; pkg-config finds {found}.");
            std::process::exit(1);
        }
    }
    let flags = Command::new("pkg-config").arg("--cflags").args(libs).output().expect("running pkg-config");
    assert!(flags.status.success(), "pkg-config: {}", String::from_utf8_lossy(&flags.stderr));
    let mut cc = cc::Build::new();
    cc.file("src/subs/ass.c").file("src/subs/pics.c").file("src/media/read.c").warnings(true);
    for f in String::from_utf8_lossy(&flags.stdout).split_whitespace() {
        cc.flag(f);
    }
    cc.compile("mps_subs");
    for l in libs {
        println!("cargo:rustc-link-lib={}", l.trim_start_matches("lib"));
    }
}

/// What mps draws with Qt, the permission prompt and the menu bar: a small library built from
/// src/prompt/qt.cpp and src/menu_bar/in_window/qt.cpp, and
/// carried inside the executable, which loads it only when it needs it (so mps starts
/// without Qt). Built when pkg-config finds Qt 6 Widgets; otherwise prompts use GTK 4.
fn qt_prompt() {
    println!("cargo:rustc-check-cfg=cfg(mps_qt)");
    println!("cargo:rerun-if-changed=src/prompt/qt.cpp");
    println!("cargo:rerun-if-changed=src/menu_bar/in_window/qt.cpp");
    let flags = Command::new("pkg-config").args(["--cflags", "--libs", "Qt6Widgets"]).output();
    let flags = match flags {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => {
            println!("cargo:warning=Qt 6 Widgets not found (pkg-config Qt6Widgets): permission prompts and the menu bar will use GTK 4 only");
            return;
        }
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("libmps_prompt_qt.so");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".into());
    let status = Command::new(&cxx)
        .args(["-std=c++17", "-O2", "-fPIC", "-shared", "-o"])
        .arg(&out)
        .args(["src/prompt/qt.cpp", "src/menu_bar/in_window/qt.cpp"])
        .args(flags.split_whitespace())
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-cfg=mps_qt");
            println!("cargo:rustc-env=MPS_QT_PROMPT_LIB={}", out.display());
        }
        // (Qt is installed, so a prompt that doesn't build is a mistake to fix, not a reason to quietly drop Qt)
        _ => panic!("building the Qt parts (src/prompt/qt.cpp, src/menu_bar/in_window/qt.cpp) with {cxx} failed; the compiler's errors are above"),
    }
}
