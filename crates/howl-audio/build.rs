//! Builds the vendored RNNoise; rnnoise/update.sh regenerates it.

use std::env::var;
use std::path::Path;

fn main() {
    let dir = Path::new("rnnoise");
    println!("cargo::rerun-if-changed={}", dir.display());
    let src = dir.join("src");
    let mut sources = vec![
        "denoise.c",
        "rnn.c",
        "pitch.c",
        "kiss_fft.c",
        "celt_lpc.c",
        "nnet.c",
        "nnet_default.c",
        "parse_lpcnet_weights.c",
        "rnnoise_data.c",
        "rnnoise_tables.c",
    ];
    let mut base = cc::Build::new();
    base.include(dir.join("include"))
        .include(&src)
        // RNNoise writes `restrict` and `inline`, which MSVC's default C
        // mode rejects.
        .std("c11")
        // The model comes from weights.bin, so the 140k-line array file is
        // not built.
        .define("USE_WEIGHTS_FILE", None)
        // The audio callback runs RNNoise; unoptimized it would not keep up
        // in a debug build of the app.
        .opt_level(2)
        // Upstream code: its warnings are not ours to fix.
        .warnings(false);
    let compiler = base.get_compiler();
    let msvc = compiler.is_like_msvc();
    let alloc = dir.join("alloc.h");
    match msvc {
        true => base.flag(format!("/FI{}", alloc.display())),
        false => base.flag("-include").flag(&alloc),
    };
    let mut simd = Vec::new();
    // Every x86_64 CPU has SSE2, which RNNoise's base build uses. Its SSE4.1
    // and AVX2 builds come in their own objects, and rnn_select_arch in
    // denoise.rs picks one when a state is created.
    if var("CARGO_CFG_TARGET_ARCH").unwrap() == "x86_64" {
        base.define("RNN_ENABLE_X86_RTCD", None);
        sources.push("x86/x86_dnn_map.c");
        if msvc {
            // MSVC defines no SSE macros. Upstream's OPUS_X86_MAY_HAVE_SSE2
            // would define this one but also include opus_defines.h, which
            // RNNoise does not ship.
            base.define("__SSE2__", None);
        }
        // cl.exe has no -m flags, so its macros stand in for what each one
        // implies: without __SSSE3__ and __FMA__, vec_avx.h falls back to
        // slower code. clang-cl takes the -m flags and needs them, as it
        // rejects intrinsics that its target features do not cover.
        let cl = msvc && !compiler.is_like_clang_cl();
        let levels: [(&str, &[&str], &[&str]); 2] = [
            (
                "x86/nnet_sse4_1.c",
                &["-msse4.1"],
                &["/D__SSE4_1__", "/D__SSSE3__"],
            ),
            (
                "x86/nnet_avx2.c",
                &["-mavx", "-mfma", "-mavx2"],
                &["/arch:AVX2", "/D__FMA__"],
            ),
        ];
        for (file, gnu, ms) in levels {
            let mut build = base.clone();
            for flag in if cl { ms } else { gnu } {
                build.flag(flag);
            }
            simd.extend(build.file(src.join(file)).compile_intermediates());
        }
    }
    base.files(sources.iter().map(|f| src.join(f)))
        .objects(simd)
        .compile("rnnoise");
}
