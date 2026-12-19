use std::path::PathBuf;

fn main() {
    if std::env::var_os("CARGO_FEATURE_NATIVE").is_none() {
        return;
    }
    let repository_vendor = PathBuf::from("../../third_party");
    let vendor = if repository_vendor.is_dir() {
        repository_vendor
    } else {
        PathBuf::from("native/vendor")
    };
    let hdiff = vendor.join("hdiff");
    let zstd_lib = vendor.join("zstd/lib");
    println!("cargo:rerun-if-changed=native/hdiff.cpp");
    println!("cargo:rerun-if-changed={}", hdiff.display());
    println!("cargo:rerun-if-changed={}", zstd_lib.display());
    let mut cpp = cc::Build::new();
    cpp.cpp(true)
        .include(&hdiff)
        .include(&zstd_lib)
        .define("_IS_USED_MULTITHREAD", "0")
        .define("_IS_OUT_DIFF_INFO", "0")
        .define("IS_NOTICE_compress_canceled", "0")
        .define("NDEBUG", None)
        .flag_if_supported("-std=c++11")
        .warnings(false)
        .file("native/hdiff.cpp");
    for name in [
        "diff.cpp",
        "private_diff/match_block.cpp",
        "private_diff/bytes_rle.cpp",
        "private_diff/suffix_string.cpp",
        "private_diff/compress_detect.cpp",
        "private_diff/limit_mem_diff/digest_matcher.cpp",
        "private_diff/limit_mem_diff/stream_serialize.cpp",
        "private_diff/libdivsufsort/divsufsort64.cpp",
        "private_diff/libdivsufsort/divsufsort.cpp",
        "private_diff/window_diff/window_matcher.cpp",
        "private_diff/window_diff/covers_range.cpp",
    ] {
        cpp.file(hdiff.join("libHDiffPatch/HDiff").join(name));
    }
    cpp.compile("slick_hdiff");
    cc::Build::new()
        .include(&hdiff)
        .define("_IS_USED_MULTITHREAD", "0")
        .define("NDEBUG", None)
        .warnings(false)
        .file(hdiff.join("libHDiffPatch/HPatch/patch.c"))
        .file(hdiff.join("libHDiffPatch/HDiff/private_diff/limit_mem_diff/adler_roll.c"))
        .compile("slick_hpatch");
}
