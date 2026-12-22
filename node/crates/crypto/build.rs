// Compiles libsecp256k1 (v0.6.0, in libsecp256k1/, unmodified) with the recovery module,
// together with three small helper functions (src/shim.c).
fn main() {
    println!("cargo:rerun-if-changed=src/shim.c");
    println!("cargo:rerun-if-changed=libsecp256k1");
    cc::Build::new()
        .file("src/shim.c")
        .include("libsecp256k1")
        .include("libsecp256k1/include")
        .include("libsecp256k1/src")
        .define("ENABLE_MODULE_RECOVERY", "1")
        .flag_if_supported("-Wno-unused-function")
        .opt_level(2)
        .warnings(false)
        .compile("chronoseq_secp256k1");
}
