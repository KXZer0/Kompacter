use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    const SOURCE: &str = "libarchive-3.8.11";
    let source = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../vendor/libarchive")
        .join(format!("{SOURCE}.tar.gz"));
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let cmake = env::var_os("CMAKE").unwrap_or_else(|| "cmake".into());
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=CMAKE");
    let extracted = Command::new(&cmake)
        .args(["-E", "tar", "xf"])
        .arg(&source)
        .current_dir(&out)
        .status()
        .expect("CMake 3.17+ is required to build the RAR reader");
    assert!(extracted.success(), "could not unpack libarchive sources");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let mut config = cmake::Config::new(out.join(SOURCE));
    config
        .profile("Release")
        .define("CMAKE_INSTALL_LIBDIR", "lib")
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("POSIX_REGEX_LIB", "NONE")
        .define(
            "ENABLE_ICONV",
            if target_os == "windows" { "OFF" } else { "ON" },
        );
    // The RAR4 and RAR5 decoders use bundled CRC and BLAKE2 implementations. Keep
    // optional tools and codecs out of the build so no extra native libraries ship.
    for feature in [
        "ACL",
        "BSDXML",
        "BZip2",
        "CAT",
        "CNG",
        "CPIO",
        "EXPAT",
        "LIBB2",
        "LIBGCC",
        "LIBXML2",
        "LZ4",
        "LZMA",
        "LZO",
        "MBEDTLS",
        "MD",
        "NETTLE",
        "OPENSSL",
        "PCRE2POSIX",
        "PCREPOSIX",
        "TAR",
        "TEST",
        "UNZIP",
        "WERROR",
        "WIN32_XMLLITE",
        "XATTR",
        "ZLIB",
        "ZSTD",
    ] {
        config.define(format!("ENABLE_{feature}"), "OFF");
    }
    let install = config.build();
    println!(
        "cargo:rustc-link-search=native={}",
        install.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=archive");
    if target_os == "macos" {
        println!("cargo:rustc-link-lib=iconv");
    } else if target_os == "windows" {
        println!("cargo:rustc-link-lib=advapi32");
        // archive_random uses Windows BCrypt even with optional crypto disabled.
        println!("cargo:rustc-link-lib=bcrypt");
    }
}
